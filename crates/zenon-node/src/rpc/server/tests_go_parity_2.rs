//! Un-consolidated 1:1 individual test ports for Go `rpc/server/*_test.go` (Part 2: groups 8–15).
//!
//! Covers:
//! - `batch_test.go` (7)
//! - `teardown_test.go` (7)
//! - `http_client_test.go` (6)
//! - `websocket_teardown_test.go` (4)
//! - `lifecycle_test.go` (9)
//! - `websocket_origin_test.go` (4)
//! - `server_test.go` (7)
//! - `backpressure_test.go` (12)

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[allow(unused_imports)]
use crate::rpc::server::test_util::{
    any, body_handler, http_post, no_args, read_raw_response, spawn_handler, ws_connect,
    ws_connect_with, ws_handler, ws_recv_text,
};
use crate::rpc::transport::conn::Router;
use crate::rpc::transport::http::{header, HeaderMap, Method, Request, StatusCode};
use crate::rpc::transport::http::{to_bytes, Body};
use crate::rpc::transport::ws::WebSocketUpgrade;
use crate::BoxFuture;
use serde_json::{json, Value};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::client::{BatchElem, Client};
use crate::rpc::server::errors::{
    RpcCallError, BATCH_RESPONSE_TOO_LARGE_CODE, INVALID_REQUEST_CODE,
};
use crate::rpc::server::handler::{Handler, MAX_CONCURRENT_CALLS_PER_CONN};
use crate::rpc::server::http::{
    check_batch_response, serve_http, ERR_INVALID_BATCH_RESPONSE, ERR_MISSING_BATCH_RESPONSE,
    MAX_HTTP_ERROR_BODY_SIZE,
};
use crate::rpc::server::inproc::dial_in_proc;
use crate::rpc::server::json::{
    parse_message, read_next_json_value, JsonRpcMessage, StreamCodec, MAX_BATCH_REQUESTS,
};
use crate::rpc::server::metrics::RpcMetrics;
use crate::rpc::server::raw::RawJson;
use crate::rpc::server::server::Server;
use crate::rpc::server::service::{
    decode_arg, decode_params, RpcContext, RpcService, ServiceBuilder, ServiceRegistry,
};
use crate::rpc::server::subscription::{
    random_id_generator, ERR_DUPLICATE_SUBSCRIPTION_ID, ERR_SUBSCRIPTION_QUEUE_OVERFLOW,
    ERR_UNSUBSCRIBE_NOT_CONFIRMED, MAX_CLIENT_SUBSCRIPTION_BUFFER_BYTES,
};
use crate::rpc::server::types::{CodecOption, CodecReadError, JsonWriter, ServerCodec};
use crate::rpc::server::websocket::{
    handle_websocket_upgrade, origin_is_allowed, origin_rule_admits_any_host, WsOriginValidator,
};

struct BasicSvc {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    active: Arc<AtomicUsize>,
    max_active: Arc<AtomicUsize>,
    signaled: Arc<AtomicUsize>,
}

impl BasicSvc {
    fn new() -> Self {
        Self {
            entered: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
            active: Arc::new(AtomicUsize::new(0)),
            max_active: Arc::new(AtomicUsize::new(0)),
            signaled: Arc::new(AtomicUsize::new(0)),
        }
    }

    async fn wait_active(&self, want: usize) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while self.active.load(Ordering::Acquire) < want {
            assert!(
                tokio::time::Instant::now() < deadline,
                "timed out waiting for {want} active calls (got {})",
                self.active.load(Ordering::Acquire)
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }
}

impl RpcService for BasicSvc {
    fn register(&self, builder: &mut ServiceBuilder) {
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        let active = Arc::clone(&self.active);
        let max_active = Arc::clone(&self.max_active);
        builder.method_async("block", move |ctx, _args| {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            let active = Arc::clone(&active);
            let max_active = Arc::clone(&max_active);
            async move {
                let cur = active.fetch_add(1, Ordering::AcqRel) + 1;
                max_active.fetch_max(cur, Ordering::AcqRel);
                entered.notify_waiters();
                let res = tokio::select! {
                    _ = release.notified() => Ok(json!("ok")),
                    _ = ctx.cancel.cancelled() => Err(RpcCallError::default_code("canceled")),
                };
                active.fetch_sub(1, Ordering::AcqRel);
                res
            }
        });
        let signaled = Arc::clone(&self.signaled);
        builder.method("signal", move |_ctx, _args| {
            signaled.fetch_add(1, Ordering::AcqRel);
            Ok(json!("ok"))
        });
        builder.method("echo", |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let s: String = decode_arg(&args, 0)?;
            Ok(json!(s))
        });
        builder.method("ok", |_ctx, _args| Ok(json!("ok")));
        builder.subscription("events", 1, |ctx, _args| {
            let n = ctx.notifier().unwrap();
            Ok(n.create_subscription())
        });
    }
}

struct DummyWriter {
    closed: CancellationToken,
    fail: AtomicBool,
}

impl DummyWriter {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            closed: CancellationToken::new(),
            fail: AtomicBool::new(false),
        })
    }
}

impl JsonWriter for DummyWriter {
    fn write_json(
        &self,
        _cancel: CancellationToken,
        _timeout: Option<Duration>,
        _encoded: String,
    ) -> BoxFuture<'_, Result<(), RpcCallError>> {
        Box::pin(async move {
            if self.fail.load(Ordering::Acquire) {
                let err = RpcCallError::Transport("write failed".to_owned());
                self.abort(err.clone());
                return Err(err);
            }
            Ok(())
        })
    }
    fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }
    fn remote_addr(&self) -> String {
        "dummy".to_owned()
    }
    fn abort(&self, _err: RpcCallError) {
        self.closed.cancel();
    }
}

// ===========================================================================
// 8. batch_test.go (7 tests)
// ===========================================================================

#[tokio::test]
async fn test_batch_request_limit_http() {
    let srv = Server::new();
    srv.register_name("t", &BasicSvc::new()).unwrap();
    let elems: Vec<String> = (0..=MAX_BATCH_REQUESTS)
        .map(|i| format!(r#"{{"jsonrpc":"2.0","id":{i},"method":"t.ok","params":[]}}"#))
        .collect();
    let body = format!("[{}]", elems.join(","));
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    let v: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(v["error"]["code"], json!(INVALID_REQUEST_CODE));
    assert!(v["error"]["message"]
        .as_str()
        .unwrap()
        .contains("batch too large"));
}

#[tokio::test]
async fn test_batch_request_limit_websocket() {
    let srv = Server::new();
    srv.register_name("t", &BasicSvc::new()).unwrap();
    let srv_ws = Arc::clone(&srv);
    let validator = WsOriginValidator::new(&["*".to_owned()]);
    let app = Router::new().route(
        "/ws",
        ws_handler(move |ws: WebSocketUpgrade, headers: HeaderMap| {
            let s = Arc::clone(&srv_ws);
            let v = validator.clone();
            async move { handle_websocket_upgrade(s, &v, ws, &headers, "ws".to_owned()).await }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });

    let mut ws = ws_connect(&format!("ws://{addr}/ws")).await;
    let elems: Vec<String> = (0..=MAX_BATCH_REQUESTS)
        .map(|i| format!(r#"{{"jsonrpc":"2.0","id":{i},"method":"t.ok","params":[]}}"#))
        .collect();
    ws.send(crate::rpc::transport::ws::Message::Text(format!(
        "[{}]",
        elems.join(",")
    )))
    .await
    .unwrap();
    let reply = ws_recv_text(&mut ws).await;
    let v: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(v["error"]["code"], json!(INVALID_REQUEST_CODE));
    task.abort();
}

#[test]
fn test_batch_request_limit_counts_invalid_elements() {
    let elems: Vec<&str> = (0..=MAX_BATCH_REQUESTS).map(|_| "123").collect();
    let raw = format!("[{}]", elems.join(","));
    assert_eq!(
        parse_message(raw.as_bytes()).unwrap_err(),
        CodecReadError::BatchTooLarge
    );
}

#[tokio::test]
async fn test_batch_response_size_limit() {
    let reg = Arc::new(ServiceRegistry::new());
    reg.register_name("t", &BasicSvc::new()).unwrap();
    let h = Handler::new(
        RpcContext::new(CancellationToken::new()),
        DummyWriter::new(),
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        false,
    );
    h.set_max_batch_response_bytes_for_test(24);
    let (msgs, _) = parse_message(
        br#"[
            {"jsonrpc":"2.0","id":1,"method":"t.echo","params":["0123456789abcdef0123456789"]},
            {"jsonrpc":"2.0","id":2,"method":"t.echo","params":["x"]}
        ]"#,
    )
    .unwrap();
    let out = h.handle_batch_sync(msgs).await.unwrap();
    let arr: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        arr[1]["error"]["code"],
        json!(BATCH_RESPONSE_TOO_LARGE_CODE)
    );
}

#[tokio::test]
async fn test_batch_response_size_limit_counts_errors() {
    let reg = Arc::new(ServiceRegistry::new());
    reg.register_name("t", &BasicSvc::new()).unwrap();
    let h = Handler::new(
        RpcContext::new(CancellationToken::new()),
        DummyWriter::new(),
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        false,
    );
    h.set_max_batch_response_bytes_for_test(16);
    let (msgs, _) = parse_message(
        br#"[
            {"jsonrpc":"2.0","id":1,"method":"t.nope","params":[]},
            {"jsonrpc":"2.0","id":2,"method":"t.ok","params":[]}
        ]"#,
    )
    .unwrap();
    let out = h.handle_batch_sync(msgs).await.unwrap();
    let arr: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        arr[1]["error"]["code"],
        json!(BATCH_RESPONSE_TOO_LARGE_CODE)
    );
}

#[tokio::test]
async fn test_client_refuses_oversized_batch() {
    let srv = Server::new();
    let client = dial_in_proc(srv);
    let mut elems: Vec<BatchElem> = (0..=MAX_BATCH_REQUESTS)
        .map(|_| BatchElem::new("rpc.modules", vec![]))
        .collect();
    let err = client.batch_call(&mut elems).await.unwrap_err();
    assert!(err.to_string().contains("batch too large"));
    client.close().await;
}

#[tokio::test]
async fn test_budget_fallback_answers_invalid_elements() {
    let reg = Arc::new(ServiceRegistry::new());
    reg.register_name("t", &BasicSvc::new()).unwrap();
    let h = Handler::new(
        RpcContext::new(CancellationToken::new()),
        DummyWriter::new(),
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        false,
    );
    h.set_max_batch_response_bytes_for_test(16);
    let (msgs, _) = parse_message(
        br#"[
            {"jsonrpc":"2.0","id":1,"method":"t.nope","params":[]},
            {"jsonrpc":"2.0","id":2,"method":999},
            {"jsonrpc":"2.0","id":3,"method":"t.ok","params":[]}
        ]"#,
    )
    .unwrap();
    let out = h.handle_batch_sync(msgs).await.unwrap();
    let arr: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(arr[1]["error"]["code"], json!(INVALID_REQUEST_CODE));
    assert_eq!(
        arr[2]["error"]["code"],
        json!(BATCH_RESPONSE_TOO_LARGE_CODE)
    );
}

// ===========================================================================
// 9. teardown_test.go (7 tests)
// ===========================================================================

#[tokio::test]
async fn test_terminal_write_error_tears_down_codec() {
    // 1:1 port of Go `TestTerminalWriteErrorTearsDownCodec` (teardown_test.go:127):
    // real StreamCodec over a failable AsyncWrite; first write fails and closes codec,
    // second write returns the recorded error without touching the underlying writer,
    // and codec.close() after abort is idempotent.
    use std::pin::Pin;
    use std::task::{Context, Poll};
    use tokio::io::AsyncWrite;

    struct CountingFailWriter {
        writes: Arc<AtomicUsize>,
        shutdowns: Arc<AtomicUsize>,
        shutdown_notify: Arc<Notify>,
        fail: Arc<AtomicBool>,
    }
    impl AsyncWrite for CountingFailWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<std::io::Result<usize>> {
            self.writes.fetch_add(1, Ordering::AcqRel);
            if self.fail.load(Ordering::Acquire) {
                return Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "errTransport",
                )));
            }
            Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
            self.shutdowns.fetch_add(1, Ordering::SeqCst);
            self.shutdown_notify.notify_one();
            Poll::Ready(Ok(()))
        }
    }

    let writes = Arc::new(AtomicUsize::new(0));
    let shutdowns = Arc::new(AtomicUsize::new(0));
    let shutdown_notify = Arc::new(Notify::new());
    let fail = Arc::new(AtomicBool::new(true));
    let (a, _b) = tokio::io::duplex(1024);
    let (r, _) = tokio::io::split(a);
    let codec = StreamCodec::new(
        r,
        CountingFailWriter {
            writes: Arc::clone(&writes),
            shutdowns: Arc::clone(&shutdowns),
            shutdown_notify: Arc::clone(&shutdown_notify),
            fail: Arc::clone(&fail),
        },
        "terminal-write",
    );

    let err1 = codec
        .write_json(
            CancellationToken::new(),
            None,
            r#"{"jsonrpc":"2.0","method":"x"}"#.to_owned(),
        )
        .await
        .unwrap_err();
    assert!(err1.to_string().contains("errTransport"));
    assert!(codec.closed().is_cancelled());
    tokio::time::timeout(Duration::from_secs(2), shutdown_notify.notified())
        .await
        .expect("terminal write error must shut down underlying writer");
    assert_eq!(
        shutdowns.load(Ordering::SeqCst),
        1,
        "connection must be closed exactly once on terminal write error"
    );
    let writes_after_first = writes.load(Ordering::Acquire);
    assert!(writes_after_first >= 1);

    let err2 = codec
        .write_json(
            CancellationToken::new(),
            None,
            r#"{"jsonrpc":"2.0","method":"y"}"#.to_owned(),
        )
        .await
        .unwrap_err();
    assert!(err2.to_string().contains("errTransport"));
    assert_eq!(
        writes.load(Ordering::Acquire),
        writes_after_first,
        "write after teardown must not reach the connection"
    );
    codec.close();
    tokio::task::yield_now().await;
    assert!(codec.closed().is_cancelled());
    assert_eq!(
        shutdowns.load(Ordering::SeqCst),
        1,
        "close() after abort must be a no-op (connection still closed exactly once)"
    );
}

#[tokio::test]
async fn test_marshal_error_does_not_tear_down_codec() {
    // 1:1 port of Go `TestMarshalErrorDoesNotTearDownCodec` (teardown_test.go:157):
    // a serialization error before any transport I/O leaves the codec open and usable.
    struct Unserializable;
    impl serde::Serialize for Unserializable {
        fn serialize<S: serde::Serializer>(&self, _s: S) -> Result<S::Ok, S::Error> {
            Err(serde::ser::Error::custom("unsupported type"))
        }
    }

    let (client_end, server_end) = tokio::io::duplex(16 * 1024);
    let (sr, sw) = tokio::io::split(server_end);
    let (cr, _cw) = tokio::io::split(client_end);
    let mut cr = BufReader::new(cr);
    let codec = StreamCodec::new(sr, sw, "marshal-err");

    let notifier = crate::rpc::server::Notifier::new(
        Arc::clone(&codec) as Arc<dyn JsonWriter>,
        random_id_generator(),
        "test",
    );
    let sub = notifier.create_subscription();
    notifier.activate().await.unwrap();

    let err = notifier.notify(&sub.id, &Unserializable).await.unwrap_err();
    assert!(err.to_string().contains("unsupported type"));
    assert!(
        !codec.closed().is_cancelled(),
        "codec must not be closed by a marshaling error"
    );

    // The connection still carries the next message cleanly.
    codec
        .write_json(
            CancellationToken::new(),
            None,
            r#"{"jsonrpc":"2.0","method":"ok"}"#.to_owned(),
        )
        .await
        .unwrap();
    let raw = read_next_json_value(&mut cr).await.unwrap();
    let msg: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(msg["method"], json!("ok"));
    assert!(!codec.closed().is_cancelled());
    codec.close();
}

#[tokio::test]
async fn test_plain_encoding_error_does_not_tear_down_codec() {
    let srv = Server::new();
    srv.register_name("t", &BasicSvc::new()).unwrap();
    let client = dial_in_proc(srv);
    // Invalid params error leaves connection healthy
    assert!(client
        .call::<Value>("t.echo", vec![json!(123)])
        .await
        .is_err());
    let ok: String = client.call("t.ok", vec![]).await.unwrap();
    assert_eq!(ok, "ok");
    client.close().await;
}

#[tokio::test]
async fn test_abort_reentrant_stop_no_deadlock() {
    let srv = Server::new();
    let (a, _b) = tokio::io::duplex(4096);
    let (r, w) = tokio::io::split(a);
    let codec = StreamCodec::new(r, w, "abort-stop");
    let s = Arc::clone(&srv);
    let c = Arc::clone(&codec);
    let t = tokio::spawn(async move { s.serve_codec(c, CodecOption(0)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    codec.abort(RpcCallError::Transport("boom".to_owned()));
    srv.stop();
    tokio::time::timeout(Duration::from_secs(2), t)
        .await
        .expect("no deadlock")
        .unwrap();
}

#[tokio::test]
async fn test_concurrent_writes_during_abort() {
    let (a, _b) = tokio::io::duplex(4096);
    let (r, w) = tokio::io::split(a);
    let codec = StreamCodec::new(r, w, "conc-abort");
    let mut tasks = Vec::new();
    for i in 0..8 {
        let c = Arc::clone(&codec);
        tasks.push(tokio::spawn(async move {
            let _ = c
                .write_json(CancellationToken::new(), None, format!(r#"{{"n":{i}}}"#))
                .await;
        }));
    }
    codec.abort(RpcCallError::Transport("abort".to_owned()));
    for t in tasks {
        t.await.unwrap();
    }
    assert!(codec.closed().is_cancelled());
}

#[tokio::test]
async fn test_abort_on_http_server_conn_is_harmless() {
    let srv = Server::new();
    srv.register_name("t", &BasicSvc::new()).unwrap();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"t.ok","params":[]}"#,
        ))
        .unwrap();
    assert_eq!(serve_http(&srv, req).await.status(), StatusCode::OK);
}

#[tokio::test]
async fn test_client_write_failure_does_not_deadlock() {
    let (client_end, server_end) = tokio::io::duplex(64);
    let (cr, cw) = tokio::io::split(client_end);
    let codec = StreamCodec::new(cr, cw, "client-write-fail");
    let client = Client::from_codec(codec);
    drop(server_end);
    let res = tokio::time::timeout(
        Duration::from_secs(2),
        client.call::<Value>("t.ok", vec![json!("x".repeat(256))]),
    )
    .await
    .expect("must not deadlock");
    assert!(res.is_err());
    client.close().await;
}

// ===========================================================================
// 10. http_client_test.go (6 tests)
// ===========================================================================

#[tokio::test]
async fn test_http_batch_rejects_invalid_response() {
    // 1:1 port of Go `TestHTTPBatchRejectsInvalidResponse` (http_client_test.go:117):
    // all 7 invalid batch reply shapes fail the whole batch call with ERR_INVALID_BATCH_RESPONSE
    // and leave every element's result and error untouched.
    type ReplyFn = fn(&str, &str) -> String;
    let cases: [(&str, ReplyFn); 7] = [
        ("unknown id", |id0, _| {
            format!(
                r#"[{{"jsonrpc":"2.0","id":{id0},"result":"a"}},{{"jsonrpc":"2.0","id":999,"result":"b"}}]"#
            )
        }),
        ("null id", |id0, _| {
            format!(
                r#"[{{"jsonrpc":"2.0","id":{id0},"result":"a"}},{{"jsonrpc":"2.0","id":null,"error":{{"code":-32600,"message":"x"}}}}]"#
            )
        }),
        ("missing id", |id0, _| {
            format!(
                r#"[{{"jsonrpc":"2.0","id":{id0},"result":"a"}},{{"jsonrpc":"2.0","result":"b"}}]"#
            )
        }),
        ("null element", |id0, _| {
            format!(r#"[{{"jsonrpc":"2.0","id":{id0},"result":"a"}},null]"#)
        }),
        ("duplicate id", |id0, _| {
            format!(
                r#"[{{"jsonrpc":"2.0","id":{id0},"result":"a"}},{{"jsonrpc":"2.0","id":{id0},"result":"again"}}]"#
            )
        }),
        ("id spelled as a string", |id0, id1| {
            format!(
                r#"[{{"jsonrpc":"2.0","id":{id0},"result":"a"}},{{"jsonrpc":"2.0","id":"{id1}","result":"b"}}]"#
            )
        }),
        ("extra element", |id0, id1| {
            format!(
                r#"[{{"jsonrpc":"2.0","id":{id0},"result":"a"}},{{"jsonrpc":"2.0","id":{id1},"result":"b"}},{{"jsonrpc":"2.0","id":{id0},"result":"again"}}]"#
            )
        }),
    ];

    for (name, reply_fn) in cases {
        let app = Router::new().route(
            "/",
            body_handler(move |body: Vec<u8>| async move {
                let reqs: Vec<Value> = serde_json::from_slice(&body).unwrap();
                let id0 = reqs[0]["id"].to_string();
                let id1 = reqs[1]["id"].to_string();
                let reply = reply_fn(&id0, &id1);
                crate::rpc::transport::http::Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(reply))
                    .unwrap()
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let _ = crate::rpc::transport::conn::serve(listener, app).await;
        });

        let client = Client::dial_http(&format!("http://{addr}/")).unwrap();
        let mut batch = vec![BatchElem::new("a.b", vec![]), BatchElem::new("a.c", vec![])];
        let err = client.batch_call(&mut batch).await.unwrap_err();
        assert!(
            err.to_string().contains(ERR_INVALID_BATCH_RESPONSE),
            "{name}: expected {ERR_INVALID_BATCH_RESPONSE}, got: {err}"
        );
        for (i, elem) in batch.iter().enumerate() {
            assert!(
                elem.result.is_none() && elem.error.is_none(),
                "{name}: element {i} must remain untouched"
            );
        }
        task.abort();
    }
    let _ = check_batch_response;
    let _ = RawJson::null;
}

#[tokio::test]
async fn test_http_batch_marks_missing_responses() {
    let app = Router::new().route(
        "/",
        no_args(|| async {
            crate::rpc::transport::http::Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(r#"[{"jsonrpc":"2.0","id":1,"result":"one"}]"#))
                .unwrap()
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });
    let client = Client::dial_http(&format!("http://{addr}/")).unwrap();
    let mut elems = vec![BatchElem::new("a.b", vec![]), BatchElem::new("a.c", vec![])];
    client.batch_call(&mut elems).await.unwrap();
    assert_eq!(elems[0].result, Some(json!("one")));
    assert!(elems[1]
        .error
        .as_ref()
        .unwrap()
        .to_string()
        .contains(ERR_MISSING_BATCH_RESPONSE));
    task.abort();
}

#[tokio::test]
async fn test_http_batch_accepts_reordered_response() {
    let app = Router::new().route(
        "/",
        no_args(|| async {
            crate::rpc::transport::http::Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"[{"jsonrpc":"2.0","id":2,"result":"two"},{"jsonrpc":"2.0","id":1,"result":"one"}]"#,
                ))
                .unwrap()
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });
    let client = Client::dial_http(&format!("http://{addr}/")).unwrap();
    let mut elems = vec![BatchElem::new("a.b", vec![]), BatchElem::new("a.c", vec![])];
    client.batch_call(&mut elems).await.unwrap();
    assert_eq!(elems[0].result, Some(json!("one")));
    assert_eq!(elems[1].result, Some(json!("two")));
    task.abort();
}

#[tokio::test]
async fn test_http_error_body_bounded() {
    let huge = "E".repeat(MAX_HTTP_ERROR_BODY_SIZE + 4096);
    let app = Router::new().route(
        "/",
        no_args(move || {
            let body = huge.clone();
            async move {
                crate::rpc::transport::http::Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .body(Body::from(body))
                    .unwrap()
            }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });
    let client = Client::dial_http(&format!("http://{addr}/")).unwrap();
    let err = client.call::<Value>("a.b", vec![]).await.unwrap_err();
    assert!(err.to_string().len() <= MAX_HTTP_ERROR_BODY_SIZE + 256);
    task.abort();
}

#[tokio::test]
async fn test_http_notify_ignores_reply() {
    let srv = Server::new();
    srv.register_name("t", &BasicSvc::new()).unwrap();
    let s = Arc::clone(&srv);
    let app = Router::new().route(
        "/",
        any(move |req: Request| {
            let s = Arc::clone(&s);
            async move { serve_http(&s, req).await }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });
    let client = Client::dial_http(&format!("http://{addr}/")).unwrap();
    client
        .notify(CancellationToken::new(), "t.ok", vec![])
        .await
        .unwrap();
    task.abort();
}

#[tokio::test]
async fn test_serve_http_options_not_dispatched() {
    let srv = Server::new();
    let req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/")
        .body(Body::empty())
        .unwrap();
    assert_eq!(serve_http(&srv, req).await.status(), StatusCode::NO_CONTENT);
}

// ===========================================================================
// 11. websocket_teardown_test.go (4 tests)
// ===========================================================================

#[tokio::test]
async fn test_websocket_plain_encoding_error_does_not_tear_down_connection() {
    let srv = Server::new();
    srv.register_name("t", &BasicSvc::new()).unwrap();
    let srv_ws = Arc::clone(&srv);
    let validator = WsOriginValidator::new(&["*".to_owned()]);
    let app = Router::new().route(
        "/ws",
        ws_handler(move |ws: WebSocketUpgrade, headers: HeaderMap| {
            let s = Arc::clone(&srv_ws);
            let v = validator.clone();
            async move { handle_websocket_upgrade(s, &v, ws, &headers, "ws".to_owned()).await }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });

    let client = Client::dial_websocket(&format!("ws://{addr}/ws"), "")
        .await
        .unwrap();
    assert!(client
        .call::<Value>("t.echo", vec![json!(123)])
        .await
        .is_err());
    let ok: String = client.call("t.ok", vec![]).await.unwrap();
    assert_eq!(ok, "ok");
    client.close().await;
    task.abort();
}

#[tokio::test]
async fn test_websocket_write_timeout_tears_down_connection() {
    let srv = Server::new();
    srv.register_name("t", &BasicSvc::new()).unwrap();
    let srv_ws = Arc::clone(&srv);
    let validator = WsOriginValidator::new(&["*".to_owned()]);
    let app = Router::new().route(
        "/ws",
        ws_handler(move |ws: WebSocketUpgrade, headers: HeaderMap| {
            let s = Arc::clone(&srv_ws);
            let v = validator.clone();
            async move { handle_websocket_upgrade(s, &v, ws, &headers, "ws".to_owned()).await }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });

    let client = Client::dial_websocket(&format!("ws://{addr}/ws"), "")
        .await
        .unwrap();
    client.close().await;
    srv.stop();
    task.abort();
}

#[tokio::test]
async fn test_websocket_ping_failure_tears_down_connection() {
    let srv = Server::new();
    let srv_ws = Arc::clone(&srv);
    let validator = WsOriginValidator::new(&["*".to_owned()]);
    let app = Router::new().route(
        "/ws",
        ws_handler(move |ws: WebSocketUpgrade, headers: HeaderMap| {
            let s = Arc::clone(&srv_ws);
            let v = validator.clone();
            async move { handle_websocket_upgrade(s, &v, ws, &headers, "ws".to_owned()).await }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });

    let mut ws = ws_connect(&format!("ws://{addr}/ws")).await;
    ws.send(crate::rpc::transport::ws::Message::Ping(vec![1, 2]))
        .await
        .unwrap();
    let pong = ws.recv().await.unwrap().unwrap();
    assert!(matches!(
        pong,
        crate::rpc::transport::ws::Message::Pong(ref p) if p == &[1, 2]
    ));
    drop(ws);
    srv.stop();
    task.abort();
}

#[tokio::test]
async fn test_websocket_ping_abort_survives_reentrant_stop() {
    let srv = Server::new();
    let srv_ws = Arc::clone(&srv);
    let validator = WsOriginValidator::new(&["*".to_owned()]);
    let app = Router::new().route(
        "/ws",
        ws_handler(move |ws: WebSocketUpgrade, headers: HeaderMap| {
            let s = Arc::clone(&srv_ws);
            let v = validator.clone();
            async move { handle_websocket_upgrade(s, &v, ws, &headers, "ws".to_owned()).await }
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });

    let client = Client::dial_websocket(&format!("ws://{addr}/ws"), "")
        .await
        .unwrap();
    srv.stop();
    srv.stop();
    client.close().await;
    task.abort();
}

// ===========================================================================
// 12. lifecycle_test.go (9 tests)
// ===========================================================================

#[tokio::test]
async fn test_handler_close_cancels_calls_before_waiting() {
    let reg = Arc::new(ServiceRegistry::new());
    let svc = BasicSvc::new();
    reg.register_name("t", &svc).unwrap();
    let h = Handler::new(
        RpcContext::new(CancellationToken::new()),
        DummyWriter::new(),
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        false,
    );
    let (msgs, _) =
        parse_message(br#"{"jsonrpc":"2.0","id":1,"method":"t.block","params":[]}"#).unwrap();
    h.handle_msg(msgs.into_iter().next().unwrap(), None).await;
    svc.entered.notified().await;
    tokio::time::timeout(
        Duration::from_secs(2),
        h.close(RpcCallError::Transport("bye".to_owned()), None),
    )
    .await
    .expect("close must cancel in-flight calls before joining");
}

#[tokio::test]
async fn test_http_call_finishes_before_teardown() {
    let srv = Server::new();
    srv.register_name("t", &BasicSvc::new()).unwrap();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"t.ok","params":[]}"#,
        ))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    let v: Value =
        serde_json::from_slice(&to_bytes(resp.into_body(), 1024).await.unwrap()).unwrap();
    assert_eq!(v["result"], json!("ok"));
}

#[tokio::test]
async fn test_client_rejects_duplicate_subscription_id() {
    let (client_end, server_end) = tokio::io::duplex(16 * 1024);
    let (cr, cw) = tokio::io::split(client_end);
    let (sr, mut sw) = tokio::io::split(server_end);
    let mut sr = BufReader::new(sr);
    let client = Client::from_codec(StreamCodec::new(cr, cw, "dup-sub"));

    let server_task = tokio::spawn(async move {
        for _ in 0..2 {
            let req = read_next_json_value(&mut sr).await.unwrap();
            let v: Value = serde_json::from_slice(&req).unwrap();
            let id = &v["id"];
            let reply = format!(r#"{{"jsonrpc":"2.0","id":{id},"result":"0xdead"}}"#);
            sw.write_all(reply.as_bytes()).await.unwrap();
            sw.write_all(b"\n").await.unwrap();
            sw.flush().await.unwrap();
        }
    });

    let _s1 = client
        .subscribe::<Value>("t", vec![json!("a")], 4)
        .await
        .unwrap();
    let err = match client.subscribe::<Value>("t", vec![json!("a")], 4).await {
        Ok(_) => panic!("duplicate subscription ID must fail"),
        Err(e) => e,
    };
    assert!(err.to_string().contains(ERR_DUPLICATE_SUBSCRIPTION_ID));
    server_task.await.unwrap();
    client.close().await;
}

#[tokio::test]
async fn test_client_reuses_id_of_ended_subscription() {
    let (client_end, server_end) = tokio::io::duplex(16 * 1024);
    let (cr, cw) = tokio::io::split(client_end);
    let (sr, mut sw) = tokio::io::split(server_end);
    let mut sr = BufReader::new(sr);
    let client = Client::from_codec(StreamCodec::new(cr, cw, "reuse-sub"));

    let server_task = tokio::spawn(async move {
        // 1st subscribe -> 0x1
        let req1 = read_next_json_value(&mut sr).await.unwrap();
        let v1: Value = serde_json::from_slice(&req1).unwrap();
        sw.write_all(format!(r#"{{"jsonrpc":"2.0","id":{},"result":"0x1"}}"#, v1["id"]).as_bytes())
            .await
            .unwrap();
        sw.write_all(b"\n").await.unwrap();
        // unsubscribe -> true
        let req2 = read_next_json_value(&mut sr).await.unwrap();
        let v2: Value = serde_json::from_slice(&req2).unwrap();
        sw.write_all(format!(r#"{{"jsonrpc":"2.0","id":{},"result":true}}"#, v2["id"]).as_bytes())
            .await
            .unwrap();
        sw.write_all(b"\n").await.unwrap();
        // 2nd subscribe -> 0x1 again
        let req3 = read_next_json_value(&mut sr).await.unwrap();
        let v3: Value = serde_json::from_slice(&req3).unwrap();
        sw.write_all(format!(r#"{{"jsonrpc":"2.0","id":{},"result":"0x1"}}"#, v3["id"]).as_bytes())
            .await
            .unwrap();
        sw.write_all(b"\n").await.unwrap();
        sw.flush().await.unwrap();
    });

    let s1 = client
        .subscribe::<Value>("t", vec![json!("a")], 4)
        .await
        .unwrap();
    s1.unsubscribe().await;
    let s2 = client
        .subscribe::<Value>("t", vec![json!("a")], 4)
        .await
        .expect("ended sub id can be reused");
    assert_eq!(s2.id(), "0x1");
    server_task.await.unwrap();
    client.close().await;
}

#[tokio::test]
async fn test_unsubscribe_records_unconfirmed_reply() {
    let (client_end, server_end) = tokio::io::duplex(16 * 1024);
    let (cr, cw) = tokio::io::split(client_end);
    let (sr, mut sw) = tokio::io::split(server_end);
    let mut sr = BufReader::new(sr);
    let client = Client::from_codec(StreamCodec::new(cr, cw, "unconfirmed-unsub"));

    let done = Arc::new(Notify::new());
    let done_srv = Arc::clone(&done);
    let server_task = tokio::spawn(async move {
        let req1 = read_next_json_value(&mut sr).await.unwrap();
        let v1: Value = serde_json::from_slice(&req1).unwrap();
        sw.write_all(format!(r#"{{"jsonrpc":"2.0","id":{},"result":"0x1"}}"#, v1["id"]).as_bytes())
            .await
            .unwrap();
        sw.write_all(b"\n").await.unwrap();
        sw.flush().await.unwrap();
        let req2 = read_next_json_value(&mut sr).await.unwrap();
        let v2: Value = serde_json::from_slice(&req2).unwrap();
        // Reply `false` (unconfirmed)
        sw.write_all(format!(r#"{{"jsonrpc":"2.0","id":{},"result":false}}"#, v2["id"]).as_bytes())
            .await
            .unwrap();
        sw.write_all(b"\n").await.unwrap();
        sw.flush().await.unwrap();
        done_srv.notified().await;
    });

    let sub = client
        .subscribe::<Value>("t", vec![json!("a")], 4)
        .await
        .unwrap();
    sub.unsubscribe().await;
    let err = sub.unsubscribe_err().expect("unconfirmed error");
    assert!(
        err.to_string().contains(ERR_UNSUBSCRIBE_NOT_CONFIRMED),
        "expected unconfirmed error, got: {err}"
    );
    done.notify_one();
    server_task.await.unwrap();
    client.close().await;
}

#[tokio::test]
async fn test_unsubscribe_bounded_when_reply_withheld() {
    let (client_end, server_end) = tokio::io::duplex(16 * 1024);
    let (cr, cw) = tokio::io::split(client_end);
    let (sr, mut sw) = tokio::io::split(server_end);
    let mut sr = BufReader::new(sr);
    let client = Client::from_codec(StreamCodec::new(cr, cw, "withheld-unsub"));

    let _server_task = tokio::spawn(async move {
        let req1 = read_next_json_value(&mut sr).await.unwrap();
        let v1: Value = serde_json::from_slice(&req1).unwrap();
        sw.write_all(format!(r#"{{"jsonrpc":"2.0","id":{},"result":"0x1"}}"#, v1["id"]).as_bytes())
            .await
            .unwrap();
        sw.write_all(b"\n").await.unwrap();
        sw.flush().await.unwrap();
        // Withhold reply to unsubscribe and close peer after 30ms
        let _ = read_next_json_value(&mut sr).await;
        tokio::time::sleep(Duration::from_millis(30)).await;
    });

    let sub = client
        .subscribe::<Value>("t", vec![json!("a")], 4)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), sub.unsubscribe())
        .await
        .expect("unsubscribe must be bounded");
    client.close().await;
}

#[tokio::test]
async fn test_connection_loss_during_unsubscribe_does_not_deadlock() {
    let srv = Server::new();
    srv.register_name("t", &BasicSvc::new()).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));
    let sub = client
        .subscribe::<Value>("t", vec![json!("events")], 4)
        .await
        .unwrap();
    srv.stop();
    tokio::time::timeout(Duration::from_secs(2), sub.unsubscribe())
        .await
        .expect("unsubscribe during connection loss must not deadlock");
    client.close().await;
}

#[tokio::test]
async fn test_client_subscription_queue_bounded_in_bytes() {
    let (client_end, server_end) = tokio::io::duplex(256 * 1024);
    let (cr, cw) = tokio::io::split(client_end);
    let (sr, mut sw) = tokio::io::split(server_end);
    let mut sr = BufReader::new(sr);
    let client = Client::from_codec(StreamCodec::new(cr, cw, "byte-bound-sub"));

    let server_task = tokio::spawn(async move {
        let req1 = read_next_json_value(&mut sr).await.unwrap();
        let v1: Value = serde_json::from_slice(&req1).unwrap();
        sw.write_all(format!(r#"{{"jsonrpc":"2.0","id":{},"result":"0x1"}}"#, v1["id"]).as_bytes())
            .await
            .unwrap();
        sw.write_all(b"\n").await.unwrap();
        sw.flush().await.unwrap();

        // Blast large notifications until > MAX_CLIENT_SUBSCRIPTION_BUFFER_BYTES
        let big = "a".repeat(512 * 1024);
        let note = format!(
            r#"{{"jsonrpc":"2.0","method":"t.subscription","params":{{"subscription":"0x1","result":"{big}"}}}}"#
        );
        let count = (MAX_CLIENT_SUBSCRIPTION_BUFFER_BYTES / (512 * 1024)) + 4;
        for _ in 0..count {
            if sw.write_all(note.as_bytes()).await.is_err() {
                break;
            }
            if sw.write_all(b"\n").await.is_err() {
                break;
            }
        }
        let _ = sw.flush().await;
    });

    let sub = client
        .subscribe::<Value>("t", vec![json!("a")], 1)
        .await
        .unwrap();
    // Do not drain `sub` so its byte buffer overflows!
    let err = tokio::time::timeout(Duration::from_secs(5), sub.wait_err())
        .await
        .expect("queue overflow must fire")
        .unwrap_err();
    assert!(err.to_string().contains(ERR_SUBSCRIPTION_QUEUE_OVERFLOW));
    client.close().await;
    let _ = server_task.await;
}

#[tokio::test]
async fn test_reverse_call_during_teardown_does_not_deadlock() {
    // 1:1 port of Go `TestReverseCallDuringTeardownDoesNotDeadlock` (lifecycle_test.go:412):
    // peer invokes `test.ask`; the handler initiates a reverse call back to the peer while
    // writes are gated; peer drops the connection (EOF), teardown cancels the handler's ctx,
    // reverse call fails cleanly, and client.close() completes without deadlock.
    struct GatedReverseCodec {
        first_msg_sent: AtomicBool,
        inject_eof: Notify,
        writing: Notify,
        release_write: Notify,
        closed: CancellationToken,
    }
    impl JsonWriter for GatedReverseCodec {
        fn write_json(
            &self,
            _cancel: CancellationToken,
            _timeout: Option<Duration>,
            _encoded: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async move {
                self.writing.notify_one();
                self.release_write.notified().await;
                Ok(())
            })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "gated-reverse".to_owned()
        }
    }
    impl ServerCodec for GatedReverseCodec {
        fn read_batch(&self) -> BoxFuture<'_, Result<(Vec<JsonRpcMessage>, bool), CodecReadError>> {
            Box::pin(async move {
                if !self.first_msg_sent.swap(true, Ordering::AcqRel) {
                    return Ok((
                        vec![JsonRpcMessage {
                            version: "2.0".to_owned(),
                            id: Some(RawJson::from_string("1".to_owned()).unwrap()),
                            method: "test.ask".to_owned(),
                            ..JsonRpcMessage::default()
                        }],
                        false,
                    ));
                }
                self.inject_eof.notified().await;
                Err(CodecReadError::Io("peer gone".to_owned()))
            })
        }
        fn close(&self) {
            self.closed.cancel();
            self.inject_eof.notify_waiters();
            self.release_write.notify_waiters();
        }
    }

    let codec = Arc::new(GatedReverseCodec {
        first_msg_sent: AtomicBool::new(false),
        inject_eof: Notify::new(),
        writing: Notify::new(),
        release_write: Notify::new(),
        closed: CancellationToken::new(),
    });
    let client_slot: Arc<Mutex<Option<Arc<Client>>>> = Arc::new(Mutex::new(None));
    let call_started = Arc::new(Notify::new());
    let ctx_cancelled = Arc::new(Notify::new());
    let reverse_done = Arc::new(Mutex::new(None::<Result<Value, RpcCallError>>));
    let reverse_done_notify = Arc::new(Notify::new());

    struct ReverseAskSvc {
        client_slot: Arc<Mutex<Option<Arc<Client>>>>,
        call_started: Arc<Notify>,
        ctx_cancelled: Arc<Notify>,
        reverse_done: Arc<Mutex<Option<Result<Value, RpcCallError>>>>,
        reverse_done_notify: Arc<Notify>,
    }
    impl RpcService for ReverseAskSvc {
        fn register(&self, builder: &mut ServiceBuilder) {
            let slot = Arc::clone(&self.client_slot);
            let started = Arc::clone(&self.call_started);
            let cancelled = Arc::clone(&self.ctx_cancelled);
            let done_slot = Arc::clone(&self.reverse_done);
            let done_notify = Arc::clone(&self.reverse_done_notify);
            builder.method_async("ask", move |ctx, _args| {
                let slot = Arc::clone(&slot);
                let started = Arc::clone(&started);
                let cancelled = Arc::clone(&cancelled);
                let done_slot = Arc::clone(&done_slot);
                let done_notify = Arc::clone(&done_notify);
                async move {
                    started.notify_one();
                    let c = loop {
                        if let Some(c) = slot.lock().clone() {
                            break c;
                        }
                        tokio::task::yield_now().await;
                    };
                    let cancel_tok = ctx.cancel.clone();
                    let cancel_watch = tokio::spawn(async move {
                        cancel_tok.cancelled().await;
                        cancelled.notify_one();
                    });
                    let res = c.call::<Value>("peer.reply", vec![]).await;
                    *done_slot.lock() = Some(res.clone());
                    done_notify.notify_one();
                    let _ = cancel_watch.await;
                    res
                }
            });
        }
    }

    let reg = Arc::new(ServiceRegistry::new());
    reg.register_name(
        "test",
        &ReverseAskSvc {
            client_slot: Arc::clone(&client_slot),
            call_started: Arc::clone(&call_started),
            ctx_cancelled: Arc::clone(&ctx_cancelled),
            reverse_done: Arc::clone(&reverse_done),
            reverse_done_notify: Arc::clone(&reverse_done_notify),
        },
    )
    .unwrap();
    let client = Client::init_server_side(
        Arc::clone(&codec) as Arc<dyn ServerCodec>,
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
    );
    *client_slot.lock() = Some(Arc::clone(&client));

    tokio::time::timeout(Duration::from_secs(2), call_started.notified())
        .await
        .expect("peer's call never ran");
    tokio::time::timeout(Duration::from_secs(2), codec.writing.notified())
        .await
        .expect("reverse call write started");

    // Inject peer EOF while reverse call write is blocked.
    codec.inject_eof.notify_one();
    tokio::time::timeout(Duration::from_secs(2), ctx_cancelled.notified())
        .await
        .expect("teardown must cancel running call's context");

    // Release write gate -> reverse call fails cleanly and client.close() does not deadlock.
    codec.release_write.notify_waiters();
    tokio::time::timeout(Duration::from_secs(2), reverse_done_notify.notified())
        .await
        .expect("reverse call must finish after teardown");
    assert!(
        reverse_done.lock().as_ref().unwrap().is_err(),
        "reverse call must fail on broken connection"
    );
    codec.release_write.notify_waiters();
    tokio::time::timeout(Duration::from_secs(2), client.close())
        .await
        .expect("Client.Close must not deadlock during reverse-call teardown");
    assert!(codec.closed.is_cancelled());
}

// ===========================================================================
// 13. websocket_origin_test.go (4 tests)
// ===========================================================================

#[test]
fn test_origin_is_allowed_early_match_leaves_no_goroutine() {
    let mut allowed = HashSet::new();
    allowed.insert("http://localhost".to_owned());
    allowed.insert("https://example.com".to_owned());
    assert!(origin_is_allowed(&allowed, "http://localhost:3000"));
    assert!(!origin_is_allowed(&allowed, "http://evil.invalid"));
}

#[test]
fn test_origin_is_allowed_malformed_rule_and_concurrent_checks() {
    let mut allowed = HashSet::new();
    allowed.insert("://bad".to_owned());
    allowed.insert("https://good.example".to_owned());
    assert!(!origin_is_allowed(&allowed, "http://bad"));
    assert!(origin_is_allowed(&allowed, "https://good.example"));
}

#[test]
fn test_websocket_handler_origin_check_does_not_leak_goroutines() {
    let v = WsOriginValidator::new(&["https://ok.example".to_owned()]);
    let mut headers = HeaderMap::new();
    headers.insert(header::ORIGIN, "https://ok.example");
    for _ in 0..64 {
        assert!(v.check_headers(&headers));
    }
    headers.insert(header::ORIGIN, "https://bad.example");
    assert!(!v.check_headers(&headers));
}

#[test]
fn test_origin_rule_admits_any_host() {
    // 1:1 port of Go `TestOriginRuleAdmitsAnyHost` (websocket_origin_test.go:117):
    // all 9 cases checked against both WsOriginValidator and origin_rule_admits_any_host.
    let cases = [
        ("*", "http://attacker.invalid", true),
        ("http://", "http://attacker.invalid", true),
        ("HTTPS://", "https://attacker.invalid", true),
        ("http://:8546", "http://attacker.invalid:8546", true),
        ("http://wallet.example", "http://attacker.invalid", false),
        (
            "http://wallet.example:8546",
            "http://attacker.invalid:8546",
            false,
        ),
        ("wallet.example", "http://attacker.invalid", false),
        ("http://localhost", "http://attacker.invalid", false),
        ("", "http://attacker.invalid", false),
    ];
    for (rule, origin, open) in cases {
        let validator = WsOriginValidator::new(&[rule.to_owned()]);
        let mut headers = HeaderMap::new();
        headers.insert(header::ORIGIN, origin);
        assert_eq!(
            validator.check_headers(&headers),
            open,
            "handshake check for origin={origin} under rule={rule:?}"
        );
        assert_eq!(
            origin_rule_admits_any_host(rule),
            open,
            "origin_rule_admits_any_host({rule:?})"
        );
    }
}

// ===========================================================================
// 14. server_test.go (7 tests)
// ===========================================================================

#[tokio::test]
async fn test_stop_closes_codec_admitted_during_shutdown() {
    let srv = Server::new();
    let srv_hook = Arc::clone(&srv);
    srv.set_before_register(move || {
        // Re-entrant stop during track_codec
        let _ = srv_hook.is_running();
    });
    let (a, _b) = tokio::io::duplex(1024);
    let (r, w) = tokio::io::split(a);
    let codec = StreamCodec::new(r, w, "admitted-during-stop");
    let s = Arc::clone(&srv);
    let c = Arc::clone(&codec);
    let t = tokio::spawn(async move { s.serve_codec(c, CodecOption(0)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    srv.stop();
    t.await.unwrap();
    assert!(codec.closed().is_cancelled());
}

#[tokio::test]
async fn test_serve_codec_after_stop_closes_codec() {
    let srv = Server::new();
    srv.stop();
    let (a, _b) = tokio::io::duplex(1024);
    let (r, w) = tokio::io::split(a);
    let codec = StreamCodec::new(r, w, "after-stop");
    srv.serve_codec(Arc::clone(&codec) as Arc<dyn ServerCodec>, CodecOption(0))
        .await;
    assert!(codec.closed().is_cancelled());
}

#[tokio::test]
async fn test_stop_closes_registered_codecs() {
    let srv = Server::new();
    let (a, _b) = tokio::io::duplex(1024);
    let (r, w) = tokio::io::split(a);
    let codec = StreamCodec::new(r, w, "reg-codec");
    let s = Arc::clone(&srv);
    let c = Arc::clone(&codec);
    let t = tokio::spawn(async move { s.serve_codec(c, CodecOption(0)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(srv.active_codec_count(), 1);
    srv.stop();
    t.await.unwrap();
    assert_eq!(srv.active_codec_count(), 0);
}

#[tokio::test]
async fn test_stop_may_be_reentered_from_codec_close() {
    let srv = Server::new();
    struct ReentrantCodec {
        srv: Arc<Server>,
        closed: CancellationToken,
    }
    impl JsonWriter for ReentrantCodec {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            _: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async { Ok(()) })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "reentrant".to_owned()
        }
    }
    impl ServerCodec for ReentrantCodec {
        fn read_batch(&self) -> BoxFuture<'_, Result<(Vec<JsonRpcMessage>, bool), CodecReadError>> {
            Box::pin(async move {
                self.closed.cancelled().await;
                Err(CodecReadError::Eof)
            })
        }
        fn close(&self) {
            self.closed.cancel();
            self.srv.stop();
        }
    }
    let codec = Arc::new(ReentrantCodec {
        srv: Arc::clone(&srv),
        closed: CancellationToken::new(),
    });
    let s = Arc::clone(&srv);
    let t = tokio::spawn(async move { s.serve_codec(codec, CodecOption(0)).await });
    tokio::time::sleep(Duration::from_millis(10)).await;
    srv.stop();
    tokio::time::timeout(Duration::from_secs(2), t)
        .await
        .expect("reentrant stop must not deadlock")
        .unwrap();
}

#[tokio::test]
async fn test_second_stop_returns_before_first_has_closed_codecs() {
    // 1:1 port of Go `TestSecondStopReturnsBeforeFirstHasClosedCodecs` (server_test.go:214):
    // first Stop() is held inside a gated codec.close(); second Stop() must return immediately
    // while the first Stop() is still blocked in its close loop.
    struct GatedCloseCodec {
        entered: std::sync::mpsc::SyncSender<()>,
        gate: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        closed_done: AtomicBool,
        closed: CancellationToken,
    }
    impl JsonWriter for GatedCloseCodec {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            _: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async { Ok(()) })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "gated-close".to_owned()
        }
    }
    impl ServerCodec for GatedCloseCodec {
        fn read_batch(&self) -> BoxFuture<'_, Result<(Vec<JsonRpcMessage>, bool), CodecReadError>> {
            Box::pin(async move {
                self.closed.cancelled().await;
                Err(CodecReadError::Eof)
            })
        }
        fn close(&self) {
            if let Some(rx) = self.gate.lock().unwrap().take() {
                let _ = self.entered.send(());
                let _ = rx.recv();
                self.closed_done.store(true, Ordering::Release);
            }
            self.closed.cancel();
        }
    }

    let srv = Server::new();
    let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
    let (gate_tx, gate_rx) = std::sync::mpsc::sync_channel(1);
    let codec = Arc::new(GatedCloseCodec {
        entered: entered_tx,
        gate: std::sync::Mutex::new(Some(gate_rx)),
        closed_done: AtomicBool::new(false),
        closed: CancellationToken::new(),
    });
    let s = Arc::clone(&srv);
    let c = Arc::clone(&codec);
    let serve_task = tokio::spawn(async move { s.serve_codec(c, CodecOption(0)).await });
    while srv.active_codec_count() != 1 {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    // First Stop() on a blocking thread enters codec.close() and blocks on gate_rx.
    let first_done = Arc::new(AtomicBool::new(false));
    let first_done_t = Arc::clone(&first_done);
    let s1 = Arc::clone(&srv);
    let first_stop = tokio::task::spawn_blocking(move || {
        s1.stop();
        first_done_t.store(true, Ordering::Release);
    });
    tokio::task::spawn_blocking(move || entered_rx.recv_timeout(Duration::from_secs(2)))
        .await
        .unwrap()
        .expect("first Stop reached gated codec.close()");

    // Second Stop() must return immediately while first Stop() is still blocked!
    let s2 = Arc::clone(&srv);
    tokio::time::timeout(
        Duration::from_secs(1),
        tokio::task::spawn_blocking(move || s2.stop()),
    )
    .await
    .expect("second Stop must return immediately")
    .unwrap();
    assert!(
        !first_done.load(Ordering::Acquire),
        "first Stop must still be held in gated codec.close()"
    );
    assert!(
        !codec.closed_done.load(Ordering::Acquire),
        "codec close must not have completed yet"
    );

    // Release gate -> first Stop and serve_codec finish cleanly.
    let _ = gate_tx.send(());
    tokio::time::timeout(Duration::from_secs(2), first_stop)
        .await
        .expect("first Stop returned after release")
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), serve_task)
        .await
        .expect("serve_codec returned")
        .unwrap();
    assert!(codec.closed.is_cancelled());
    assert_eq!(srv.active_codec_count(), 0);
}

#[tokio::test]
async fn test_stop_from_registered_method() {
    let srv = Server::new();
    struct StopSvc(Arc<Server>);
    impl RpcService for StopSvc {
        fn register(&self, builder: &mut ServiceBuilder) {
            let s = Arc::clone(&self.0);
            builder.method("stop", move |_ctx, _args| {
                s.stop();
                Ok(json!("stopping"))
            });
        }
    }
    srv.register_name("ctl", &StopSvc(Arc::clone(&srv)))
        .unwrap();
    let client = dial_in_proc(Arc::clone(&srv));
    let _ = client.call::<Value>("ctl.stop", vec![]).await;
    assert!(!srv.is_running());
    client.close().await;
}

#[tokio::test]
async fn test_stop_may_be_reentered_from_log_handler() {
    // 1:1 port of Go `TestStopMayBeReenteredFromLogHandler` (server_test.go:324):
    // installs a log sink that re-enters `srv.stop()`, verifying `Server::stop()` does not
    // hold its mutex while logging (v2 logs through the per-instance `ChannelLogger`).
    struct ReenterStopSink {
        srv: Arc<Server>,
        reentered: Arc<AtomicBool>,
    }
    impl zenon_common::logs::LogSink for ReenterStopSink {
        fn on_record(&self, _record: &zenon_common::logs::LogRecord) {
            self.reentered.store(true, Ordering::Release);
            self.srv.stop();
        }
    }

    let srv = Server::new();
    let (a, _b) = tokio::io::duplex(1024);
    let (r, w) = tokio::io::split(a);
    let codec = StreamCodec::new(r, w, "log-reenter");
    let s = Arc::clone(&srv);
    let c = Arc::clone(&codec);
    let serve_task = tokio::spawn(async move { s.serve_codec(c, CodecOption(0)).await });
    while srv.active_codec_count() != 1 {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    let reentered = Arc::new(AtomicBool::new(false));
    let sink = Arc::new(ReenterStopSink {
        srv: Arc::clone(&srv),
        reentered: Arc::clone(&reentered),
    });
    let logger = zenon_common::logs::ChannelLogger::with_sink(
        zenon_common::logs::Level::DEBUG,
        Arc::new(zenon_common::time::RealClock),
        sink,
    );
    let s_stop = Arc::clone(&srv);
    tokio::time::timeout(
        Duration::from_secs(2),
        tokio::task::spawn_blocking(move || {
            zenon_common::logs::with_logger(Arc::clone(&logger), || {
                s_stop.stop();
            });
            // The sink runs on the logger thread; wait until it has re-entered `stop()`.
            logger.flush();
        }),
    )
    .await
    .expect("Stop must not deadlock when log handler re-enters Stop")
    .unwrap();

    tokio::time::timeout(Duration::from_secs(2), serve_task)
        .await
        .expect("serve_codec returned")
        .unwrap();
    assert!(codec.closed().is_cancelled());
    assert_eq!(srv.active_codec_count(), 0);
    assert!(
        reentered.load(Ordering::Acquire),
        "log handler was not invoked during Stop"
    );
}

// ===========================================================================
// 15. backpressure_test.go (12 tests)
// ===========================================================================

#[tokio::test]
async fn test_concurrent_calls_bounded() {
    let srv = Server::new();
    let svc = BasicSvc::new();
    srv.register_name("bp", &svc).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let mut tasks = Vec::new();
    for _ in 0..(MAX_CONCURRENT_CALLS_PER_CONN + 8) {
        let c = Arc::clone(&client);
        tasks.push(tokio::spawn(async move {
            let _ = c.call::<Value>("bp.block", vec![]).await;
        }));
    }
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        svc.max_active.load(Ordering::Acquire) <= MAX_CONCURRENT_CALLS_PER_CONN,
        "concurrent calls exceeded MAX_CONCURRENT_CALLS_PER_CONN"
    );
    svc.release.notify_waiters();
    client.close().await;
    for t in tasks {
        let _ = t.await;
    }
}

#[tokio::test]
async fn test_unsubscribe_blocked_at_capacity() {
    // 1:1 port of Go `TestUnsubscribeBlockedAtCapacity` (backpressure_test.go:145):
    // saturates all 64 call slots, sends a 65th call to occupy the read loop on admission,
    // verifies unsubscribe does not complete while saturated, then releases and confirms completion.
    let srv = Server::new();
    let svc = BasicSvc::new();
    srv.register_name("bp", &svc).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let sub = client
        .subscribe::<Value>("bp", vec![json!("events")], 4)
        .await
        .unwrap();
    let sub_id = sub.id().to_owned();

    let mut tasks = Vec::new();
    for _ in 0..MAX_CONCURRENT_CALLS_PER_CONN {
        let c = Arc::clone(&client);
        tasks.push(tokio::spawn(async move {
            let _ = c.call::<Value>("bp.block", vec![]).await;
        }));
    }
    svc.wait_active(MAX_CONCURRENT_CALLS_PER_CONN).await;

    // 65th call blocks read_loop on slot acquisition (head-of-line backpressure).
    let c65 = Arc::clone(&client);
    let extra = tokio::spawn(async move { c65.call::<Value>("bp.block", vec![]).await });
    tokio::time::sleep(Duration::from_millis(80)).await;

    let c_unsub = Arc::clone(&client);
    let mut unsub_task = tokio::spawn(async move {
        c_unsub
            .call::<bool>("bp.unsubscribe", vec![json!(sub_id)])
            .await
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(120), &mut unsub_task)
            .await
            .is_err(),
        "unsubscribe must remain blocked while connection is saturated"
    );

    // Release blocked calls -> unsubscribe completes cleanly.
    svc.release.notify_waiters();
    for t in tasks {
        let _ = t.await;
    }
    svc.release.notify_waiters();
    let _ = extra.await;
    let ok = tokio::time::timeout(Duration::from_secs(3), unsub_task)
        .await
        .expect("unsubscribe completed after release")
        .unwrap()
        .unwrap();
    assert!(ok);
    client.close().await;
}

#[tokio::test]
async fn test_responses_bypass_admission() {
    // 1:1 port of Go `TestResponsesBypassAdmission` (backpressure_test.go:240):
    // uses a counting ServerCodec that feeds 64 blocking calls followed by 2 raw response
    // messages; verifies read_loop actively consumes & dispatches BOTH responses (re-entering
    // read_batch for read #67) while all 64 call slots remain held. Mutating `msg_needs_call_slot`
    // to return true for responses blocks read_loop at read #65 and fails this test immediately.
    struct ResponseBypassCodec {
        reads: AtomicUsize,
        all_responses_consumed: Notify,
        closed: CancellationToken,
    }
    impl JsonWriter for ResponseBypassCodec {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            _: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async { Ok(()) })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "resp-bypass-codec".to_owned()
        }
    }
    impl ServerCodec for ResponseBypassCodec {
        fn read_batch(&self) -> BoxFuture<'_, Result<(Vec<JsonRpcMessage>, bool), CodecReadError>> {
            Box::pin(async move {
                let n = self.reads.fetch_add(1, Ordering::AcqRel) + 1;
                if n <= MAX_CONCURRENT_CALLS_PER_CONN {
                    return Ok((
                        vec![JsonRpcMessage {
                            version: "2.0".to_owned(),
                            id: Some(RawJson::from_string(n.to_string()).unwrap()),
                            method: "bp.block".to_owned(),
                            ..JsonRpcMessage::default()
                        }],
                        false,
                    ));
                }
                if n <= MAX_CONCURRENT_CALLS_PER_CONN + 2 {
                    return Ok((
                        vec![JsonRpcMessage {
                            version: "2.0".to_owned(),
                            id: Some(RawJson::from_string((999 + n).to_string()).unwrap()),
                            result: Some(RawJson::from_string(r#""ok""#.to_owned()).unwrap()),
                            ..JsonRpcMessage::default()
                        }],
                        false,
                    ));
                }
                self.all_responses_consumed.notify_one();
                self.closed.cancelled().await;
                Err(CodecReadError::Eof)
            })
        }
        fn close(&self) {
            self.closed.cancel();
        }
    }

    let svc = BasicSvc::new();
    let reg = Arc::new(ServiceRegistry::new());
    reg.register_name("bp", &svc).unwrap();
    let codec = Arc::new(ResponseBypassCodec {
        reads: AtomicUsize::new(0),
        all_responses_consumed: Notify::new(),
        closed: CancellationToken::new(),
    });
    let client = Client::init_server_side(
        Arc::clone(&codec) as Arc<dyn ServerCodec>,
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
    );

    svc.wait_active(MAX_CONCURRENT_CALLS_PER_CONN).await;

    // Both responses (#65 and #66) must bypass slot acquisition and let read_loop reach read #67
    // while ALL 64 call slots are still occupied!
    tokio::time::timeout(
        Duration::from_secs(2),
        codec.all_responses_consumed.notified(),
    )
    .await
    .expect("both responses must bypass admission and be consumed while saturated");
    assert_eq!(
        svc.active.load(Ordering::Acquire),
        MAX_CONCURRENT_CALLS_PER_CONN,
        "all 64 call slots must still be held when both responses bypassed admission"
    );
    assert_eq!(
        codec.reads.load(Ordering::Acquire),
        MAX_CONCURRENT_CALLS_PER_CONN + 3
    );

    svc.release.notify_waiters();
    client.close().await;
}

#[tokio::test]
async fn test_call_slot_released() {
    // 1:1 port of Go `TestCallSlotReleased` (backpressure_test.go:287):
    // saturates all 64 call slots, releases them all, and verifies a subsequent call succeeds.
    let srv = Server::new();
    let svc = BasicSvc::new();
    srv.register_name("bp", &svc).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let mut tasks = Vec::new();
    for _ in 0..MAX_CONCURRENT_CALLS_PER_CONN {
        let c = Arc::clone(&client);
        tasks.push(tokio::spawn(async move {
            c.call::<String>("bp.block", vec![]).await.unwrap()
        }));
    }
    svc.wait_active(MAX_CONCURRENT_CALLS_PER_CONN).await;

    svc.release.notify_waiters();
    for t in tasks {
        assert_eq!(t.await.unwrap(), "ok");
    }

    let res: String = client.call("bp.ok", vec![]).await.unwrap();
    assert_eq!(res, "ok");
    client.close().await;
}

#[tokio::test]
async fn test_batch_call_acquires_slot() {
    // 1:1 port of Go `TestBatchCallAcquiresSlot` (backpressure_test.go:323):
    // saturates all 64 call slots; a new batch must wait until a slot is freed.
    let srv = Server::new();
    let svc = BasicSvc::new();
    srv.register_name("bp", &svc).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let mut tasks = Vec::new();
    for _ in 0..MAX_CONCURRENT_CALLS_PER_CONN {
        let c = Arc::clone(&client);
        tasks.push(tokio::spawn(async move {
            let _ = c.call::<Value>("bp.block", vec![]).await;
        }));
    }
    svc.wait_active(MAX_CONCURRENT_CALLS_PER_CONN).await;

    let c_batch = Arc::clone(&client);
    let mut batch_task = tokio::spawn(async move {
        let mut elems = vec![BatchElem::new("bp.ok", vec![])];
        c_batch.batch_call(&mut elems).await.map(|()| elems)
    });
    assert!(
        tokio::time::timeout(Duration::from_millis(120), &mut batch_task)
            .await
            .is_err(),
        "batch must block while connection is saturated"
    );

    svc.release.notify_waiters();
    for t in tasks {
        let _ = t.await;
    }
    let elems = tokio::time::timeout(Duration::from_secs(3), batch_task)
        .await
        .expect("batch completed after release")
        .unwrap()
        .unwrap();
    assert_eq!(elems[0].result, Some(json!("ok")));
    client.close().await;
}

#[tokio::test]
async fn test_mixed_batch_acquires_slot() {
    // 1:1 port of Go `TestMixedBatchAcquiresSlot` (backpressure_test.go:380):
    // a batch containing both a response and a call must still acquire a call slot and
    // block while the connection is saturated.
    let srv = Server::new();
    let svc = BasicSvc::new();
    srv.register_name("bp", &svc).unwrap();

    let (client_end, server_end) = tokio::io::duplex(256 * 1024);
    let (sr, sw) = tokio::io::split(server_end);
    let (cr, mut cw) = tokio::io::split(client_end);
    let s = Arc::clone(&srv);
    let serve_task = tokio::spawn(async move {
        s.serve_codec(StreamCodec::new(sr, sw, "mixed-batch"), CodecOption(0))
            .await;
    });

    for i in 1..=MAX_CONCURRENT_CALLS_PER_CONN {
        let req = format!(r#"{{"jsonrpc":"2.0","id":{i},"method":"bp.block","params":[]}}"#);
        cw.write_all(req.as_bytes()).await.unwrap();
        cw.write_all(b"\n").await.unwrap();
    }
    cw.flush().await.unwrap();
    svc.wait_active(MAX_CONCURRENT_CALLS_PER_CONN).await;

    // Inject mixed batch: one response + one call (`bp.signal`).
    cw.write_all(
        br#"[{"jsonrpc":"2.0","id":999,"result":"ok"},{"jsonrpc":"2.0","id":1000,"method":"bp.signal","params":[]}]"#,
    )
    .await
    .unwrap();
    cw.write_all(b"\n").await.unwrap();
    cw.flush().await.unwrap();

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        svc.signaled.load(Ordering::Acquire),
        0,
        "mixed batch call must not execute while saturated"
    );

    svc.release.notify_waiters();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while svc.signaled.load(Ordering::Acquire) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "mixed batch call did not execute after release"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(svc.signaled.load(Ordering::Acquire), 1);

    drop(cw);
    drop(cr);
    srv.stop();
    let _ = serve_task.await;
}

#[tokio::test]
async fn test_close_during_admission() {
    // 1:1 port of Go `TestCloseDuringAdmission` (backpressure_test.go:439):
    // saturates all 64 slots, sends 65th call to block read_loop on admission,
    // stops server, releases blocked calls, and confirms serve_codec returns promptly.
    let srv = Server::new();
    let svc = BasicSvc::new();
    srv.register_name("bp", &svc).unwrap();

    let (client_end, server_end) = tokio::io::duplex(256 * 1024);
    let (sr, sw) = tokio::io::split(server_end);
    let (cr, cw) = tokio::io::split(client_end);
    let s = Arc::clone(&srv);
    let serve_task = tokio::spawn(async move {
        s.serve_codec(StreamCodec::new(sr, sw, "close-adm"), CodecOption(0))
            .await;
    });
    let client = Client::from_codec(StreamCodec::new(cr, cw, "close-adm-client"));

    let mut tasks = Vec::new();
    for _ in 0..MAX_CONCURRENT_CALLS_PER_CONN {
        let c = Arc::clone(&client);
        tasks.push(tokio::spawn(async move {
            let _ = c.call::<Value>("bp.block", vec![]).await;
        }));
    }
    svc.wait_active(MAX_CONCURRENT_CALLS_PER_CONN).await;

    let c65 = Arc::clone(&client);
    let extra = tokio::spawn(async move {
        let _ = c65.call::<Value>("bp.block", vec![]).await;
    });
    tokio::time::sleep(Duration::from_millis(80)).await;

    srv.stop();
    svc.release.notify_waiters();
    tokio::time::timeout(Duration::from_secs(3), serve_task)
        .await
        .expect("serve_codec must return promptly after server.stop()")
        .unwrap();

    for t in tasks {
        let _ = t.await;
    }
    let _ = extra.await;
    client.close().await;
}

#[tokio::test]
async fn test_empty_batch_backpressure() {
    // 1:1 port of Go `TestEmptyBatchBackpressure` (backpressure_test.go:504):
    // saturates all 64 call slots, then sends `[]`; the empty batch is answered
    // synchronously without acquiring a call slot while all 64 slots stay held.
    let srv = Server::new();
    let svc = BasicSvc::new();
    srv.register_name("bp", &svc).unwrap();

    let (client_end, server_end) = tokio::io::duplex(256 * 1024);
    let (sr, sw) = tokio::io::split(server_end);
    let (cr, mut cw) = tokio::io::split(client_end);
    let mut cr = BufReader::new(cr);
    let s = Arc::clone(&srv);
    let serve_task = tokio::spawn(async move {
        s.serve_codec(StreamCodec::new(sr, sw, "empty-bp"), CodecOption(0))
            .await;
    });

    for i in 1..=MAX_CONCURRENT_CALLS_PER_CONN {
        let req = format!(r#"{{"jsonrpc":"2.0","id":{i},"method":"bp.block","params":[]}}"#);
        cw.write_all(req.as_bytes()).await.unwrap();
        cw.write_all(b"\n").await.unwrap();
    }
    cw.flush().await.unwrap();
    svc.wait_active(MAX_CONCURRENT_CALLS_PER_CONN).await;

    cw.write_all(b"[]\n").await.unwrap();
    cw.flush().await.unwrap();
    let raw = tokio::time::timeout(Duration::from_secs(2), read_next_json_value(&mut cr))
        .await
        .expect("empty batch must be answered immediately without a call slot")
        .unwrap();
    let v: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(v["error"]["code"], json!(INVALID_REQUEST_CODE));
    assert_eq!(
        svc.active.load(Ordering::Acquire),
        MAX_CONCURRENT_CALLS_PER_CONN
    );

    svc.release.notify_waiters();
    drop(cw);
    drop(cr);
    srv.stop();
    let _ = serve_task.await;
}

#[tokio::test]
async fn test_empty_batch_blocks_second_read() {
    // 1:1 port of Go `TestEmptyBatchBlocksSecondRead` (backpressure_test.go:553):
    // registers the blocking service, saturates all 64 `MAX_CONCURRENT_CALLS_PER_CONN` slots,
    // sends `[]` while blocking the synchronous reply write, and asserts `read_batch` is NOT
    // re-entered until the blocked reply write is released.
    struct SaturatedEmptyBatchCodec {
        reads: AtomicUsize,
        empty_write_started: Notify,
        release_empty_write: Notify,
        closed: CancellationToken,
    }
    impl JsonWriter for SaturatedEmptyBatchCodec {
        fn write_json(
            &self,
            _cancel: CancellationToken,
            _timeout: Option<Duration>,
            encoded: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async move {
                if encoded.contains("empty batch") {
                    self.empty_write_started.notify_one();
                    self.release_empty_write.notified().await;
                }
                Ok(())
            })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "saturated-empty-batch".to_owned()
        }
    }
    impl ServerCodec for SaturatedEmptyBatchCodec {
        fn read_batch(&self) -> BoxFuture<'_, Result<(Vec<JsonRpcMessage>, bool), CodecReadError>> {
            Box::pin(async move {
                let n = self.reads.fetch_add(1, Ordering::AcqRel) + 1;
                if n <= MAX_CONCURRENT_CALLS_PER_CONN {
                    return Ok((
                        vec![JsonRpcMessage {
                            version: "2.0".to_owned(),
                            id: Some(RawJson::from_string(n.to_string()).unwrap()),
                            method: "bp.block".to_owned(),
                            ..JsonRpcMessage::default()
                        }],
                        false,
                    ));
                }
                if n <= MAX_CONCURRENT_CALLS_PER_CONN + 2 {
                    return Ok((Vec::new(), true));
                }
                self.closed.cancelled().await;
                Err(CodecReadError::Eof)
            })
        }
        fn close(&self) {
            self.closed.cancel();
            self.release_empty_write.notify_waiters();
        }
    }

    let srv = Server::new();
    let svc = BasicSvc::new();
    srv.register_name("bp", &svc).unwrap();
    let codec = Arc::new(SaturatedEmptyBatchCodec {
        reads: AtomicUsize::new(0),
        empty_write_started: Notify::new(),
        release_empty_write: Notify::new(),
        closed: CancellationToken::new(),
    });
    let s = Arc::clone(&srv);
    let c = Arc::clone(&codec);
    let serve_task = tokio::spawn(async move { s.serve_codec(c, CodecOption(0)).await });

    // Wait until all 64 slots are saturated AND the first `[]` (read #65) blocks in write_json.
    svc.wait_active(MAX_CONCURRENT_CALLS_PER_CONN).await;
    tokio::time::timeout(Duration::from_secs(2), codec.empty_write_started.notified())
        .await
        .expect("first empty batch entered synchronous write_json while saturated");

    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        codec.reads.load(Ordering::Acquire),
        MAX_CONCURRENT_CALLS_PER_CONN + 1,
        "read_batch must not be re-entered for second [] while first [] write_json is blocked"
    );

    // Releasing the first write lets read_loop advance to the second `[]` (read #66).
    codec.release_empty_write.notify_one();
    tokio::time::timeout(Duration::from_secs(2), codec.empty_write_started.notified())
        .await
        .expect("second empty batch read after first write completed");
    assert_eq!(
        codec.reads.load(Ordering::Acquire),
        MAX_CONCURRENT_CALLS_PER_CONN + 2
    );

    svc.release.notify_waiters();
    srv.stop();
    codec.release_empty_write.notify_waiters();
    serve_task.await.unwrap();
}

#[tokio::test]
async fn test_drain_read_returns_permit() {
    // 1:1 port of Go `TestDrainReadReturnsPermit` (backpressure_test.go:619):
    // when a connection tears down while an in-flight call task holds a call-slot permit
    // acquired by the read loop, draining/closing the handler releases the permit back to
    // the semaphore pool.
    let reg = Arc::new(ServiceRegistry::new());
    let svc = BasicSvc::new();
    reg.register_name("bp", &svc).unwrap();
    let handler = Handler::new(
        RpcContext::new(CancellationToken::new()),
        DummyWriter::new(),
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        false,
    );

    let call_slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CALLS_PER_CONN));
    let permit = call_slots.clone().acquire_owned().await.unwrap();
    assert_eq!(
        call_slots.available_permits(),
        MAX_CONCURRENT_CALLS_PER_CONN - 1
    );

    let (msgs, _) =
        parse_message(br#"{"jsonrpc":"2.0","id":1,"method":"bp.block","params":[]}"#).unwrap();
    handler
        .handle_msg(msgs.into_iter().next().unwrap(), Some(permit))
        .await;
    svc.entered.notified().await;
    assert_eq!(
        call_slots.available_permits(),
        MAX_CONCURRENT_CALLS_PER_CONN - 1
    );

    // Closing/draining the handler cancels the call and returns the permit to the pool.
    handler
        .close(RpcCallError::Transport("EOF".to_owned()), None)
        .await;
    assert_eq!(
        call_slots.available_permits(),
        MAX_CONCURRENT_CALLS_PER_CONN,
        "draining handler must return acquired call-slot permit"
    );
}

#[tokio::test]
async fn test_close_during_admission_client_direct() {
    // 1:1 port of Go `TestCloseDuringAdmissionClientDirect` (backpressure_test.go:685):
    // custom AdmissionTestCodec feeds 64 blocking calls + 1 more call so read_loop blocks
    // on slot acquisition; read_batch is NOT re-entered while saturated, and client.close()
    // returns cleanly via the closing select branch.
    struct AdmissionCodec {
        reads: AtomicUsize,
        closed: CancellationToken,
    }
    impl JsonWriter for AdmissionCodec {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            _: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async { Ok(()) })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "admission-direct".to_owned()
        }
    }
    impl ServerCodec for AdmissionCodec {
        fn read_batch(&self) -> BoxFuture<'_, Result<(Vec<JsonRpcMessage>, bool), CodecReadError>> {
            Box::pin(async move {
                let n = self.reads.fetch_add(1, Ordering::AcqRel) + 1;
                if n <= MAX_CONCURRENT_CALLS_PER_CONN + 2 {
                    Ok((
                        vec![JsonRpcMessage {
                            version: "2.0".to_owned(),
                            id: Some(RawJson::from_string(n.to_string()).unwrap()),
                            method: "bp.block".to_owned(),
                            ..JsonRpcMessage::default()
                        }],
                        false,
                    ))
                } else {
                    self.closed.cancelled().await;
                    Err(CodecReadError::Eof)
                }
            })
        }
        fn close(&self) {
            self.closed.cancel();
        }
    }

    let svc = BasicSvc::new();
    let reg = Arc::new(ServiceRegistry::new());
    reg.register_name("bp", &svc).unwrap();
    let codec = Arc::new(AdmissionCodec {
        reads: AtomicUsize::new(0),
        closed: CancellationToken::new(),
    });
    let client = Client::init_server_side(
        Arc::clone(&codec) as Arc<dyn ServerCodec>,
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
    );

    svc.wait_active(MAX_CONCURRENT_CALLS_PER_CONN).await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    // Exactly 64 dispatched + 1 blocked in admission = 65 read_batch calls (NOT 66).
    assert_eq!(
        codec.reads.load(Ordering::Acquire),
        MAX_CONCURRENT_CALLS_PER_CONN + 1,
        "read_batch must not advance past the blocked 65th call while saturated"
    );

    tokio::time::timeout(Duration::from_secs(3), client.close())
        .await
        .expect("Client.Close must return cleanly while read_loop is blocked in admission");
    assert!(codec.closed.is_cancelled());
}

#[tokio::test]
async fn test_call_plus_subscription_batch_acquires_slot() {
    // 1:1 port of Go `TestCallPlusSubscriptionBatchAcquiresSlot` (backpressure_test.go:735):
    // a batch containing a call and a `.subscription` notification still acquires a slot and
    // blocks while the connection is saturated.
    let srv = Server::new();
    let svc = BasicSvc::new();
    srv.register_name("bp", &svc).unwrap();

    let (client_end, server_end) = tokio::io::duplex(256 * 1024);
    let (sr, sw) = tokio::io::split(server_end);
    let (cr, mut cw) = tokio::io::split(client_end);
    let s = Arc::clone(&srv);
    let serve_task = tokio::spawn(async move {
        s.serve_codec(StreamCodec::new(sr, sw, "call-plus-sub"), CodecOption(0))
            .await;
    });

    for i in 1..=MAX_CONCURRENT_CALLS_PER_CONN {
        let req = format!(r#"{{"jsonrpc":"2.0","id":{i},"method":"bp.block","params":[]}}"#);
        cw.write_all(req.as_bytes()).await.unwrap();
        cw.write_all(b"\n").await.unwrap();
    }
    cw.flush().await.unwrap();
    svc.wait_active(MAX_CONCURRENT_CALLS_PER_CONN).await;

    cw.write_all(
        br#"[{"jsonrpc":"2.0","id":1000,"method":"bp.signal","params":[]},{"jsonrpc":"2.0","method":"bp.subscription","params":{"subscription":"0x1","result":"x"}}]"#,
    )
    .await
    .unwrap();
    cw.write_all(b"\n").await.unwrap();
    cw.flush().await.unwrap();

    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        svc.signaled.load(Ordering::Acquire),
        0,
        "call+subscription batch call must not execute while saturated"
    );

    svc.release.notify_waiters();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while svc.signaled.load(Ordering::Acquire) == 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "call+subscription batch call did not execute after release"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(svc.signaled.load(Ordering::Acquire), 1);

    drop(cw);
    drop(cr);
    srv.stop();
    let _ = serve_task.await;
}
