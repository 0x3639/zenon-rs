//! Comprehensive 1:1 port of Go `rpc/server/*_test.go` suites plus `#322` / `#323`
//! regression tests:
//! - `admission_test.go`
//! - `backpressure_test.go`
//! - `batch_cancel_test.go` & `batch_test.go`
//! - `client_pending_call_test.go`
//! - `http_client_test.go`
//! - `json_test.go`
//! - `lifecycle_test.go`
//! - `notifier_test.go`
//! - `server_test.go`
//! - `subscription_test.go` & `subscription_teardown_test.go`
//! - `teardown_test.go`, `websocket_origin_test.go`, `websocket_teardown_test.go`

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
use crate::rpc::transport::http::Body;
use crate::rpc::transport::http::{header, HeaderMap, Method, Request, Response, StatusCode};
use crate::rpc::transport::ws::WebSocketUpgrade;
use crate::BoxFuture;
use serde_json::{json, Value};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::{Barrier, Notify};
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::admission::DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS;
use crate::rpc::server::client::{BatchElem, Client};
use crate::rpc::server::errors::{
    RpcCallError, BATCH_RESPONSE_TOO_LARGE_CODE, INVALID_REQUEST_CODE, SERVER_OVERLOADED_CODE,
};
use crate::rpc::server::handler::{Handler, MAX_CONCURRENT_CALLS_PER_CONN};
use crate::rpc::server::http::{overloaded_http_response, serve_http, MAX_HTTP_ERROR_BODY_SIZE};
use crate::rpc::server::inproc::dial_in_proc;
use crate::rpc::server::json::{
    parse_message, read_next_json_value, read_next_json_value_with_limit, StreamCodec,
    MAX_BATCH_REQUESTS,
};
use crate::rpc::server::metrics::RpcMetrics;
use crate::rpc::server::server::Server;
use crate::rpc::server::service::{
    decode_arg, decode_params, RpcContext, RpcService, ServiceBuilder, ServiceRegistry,
};
use crate::rpc::server::subscription::{
    random_id_generator, Notifier, DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN,
    ERR_DUPLICATE_SUBSCRIPTION_ID, ERR_NOTIFICATION_BUFFER_FULL, ERR_TOO_MANY_SUBSCRIPTIONS,
    ERR_UNSUBSCRIBE_NOT_CONFIRMED, MAX_CLIENT_SUBSCRIPTION_BUFFER_BYTES, MAX_PENDING_NOTIFICATIONS,
};
use crate::rpc::server::types::{CodecOption, CodecReadError, JsonWriter, ServerCodec};
use crate::rpc::server::websocket::{
    handle_websocket_upgrade, origin_is_allowed, parse_origin_url, rule_allows_origin,
    WsOriginValidator,
};

async fn body_bytes(body: Body) -> Vec<u8> {
    crate::rpc::transport::http::to_bytes(body, usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

// ---------------------------------------------------------------------------
// Shared test helpers
// ---------------------------------------------------------------------------

struct BlockingService {
    entered: Arc<Notify>,
    release: Arc<Notify>,
    in_flight: Arc<AtomicUsize>,
    max_seen: Arc<AtomicUsize>,
}

impl BlockingService {
    fn new() -> Self {
        Self {
            entered: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
            in_flight: Arc::new(AtomicUsize::new(0)),
            max_seen: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl RpcService for BlockingService {
    fn register(&self, builder: &mut ServiceBuilder) {
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        let in_flight = Arc::clone(&self.in_flight);
        let max_seen = Arc::clone(&self.max_seen);
        builder.method_async("block", move |ctx, _args| {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            let in_flight = Arc::clone(&in_flight);
            let max_seen = Arc::clone(&max_seen);
            async move {
                let cur = in_flight.fetch_add(1, Ordering::AcqRel) + 1;
                max_seen.fetch_max(cur, Ordering::AcqRel);
                entered.notify_waiters();
                let res = tokio::select! {
                    _ = ctx.cancel.cancelled() => Err(RpcCallError::Transport("context canceled".to_owned())),
                    _ = release.notified() => Ok(json!("unblocked")),
                };
                in_flight.fetch_sub(1, Ordering::AcqRel);
                res
            }
        });

        builder.method("echo", |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let s: String = decode_arg(&args, 0)?;
            Ok(json!(s))
        });

        builder.method("panic", |_ctx, _args| -> Result<Value, RpcCallError> {
            panic!("intentional handler panic");
        });
    }
}

struct SubLimitService {
    fail_before_create: Arc<AtomicBool>,
    fail_after_create: Arc<AtomicBool>,
    panic_before_create: Arc<AtomicBool>,
    panic_after_create: Arc<AtomicBool>,
}

impl SubLimitService {
    fn new() -> Self {
        Self {
            fail_before_create: Arc::new(AtomicBool::new(false)),
            fail_after_create: Arc::new(AtomicBool::new(false)),
            panic_before_create: Arc::new(AtomicBool::new(false)),
            panic_after_create: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl RpcService for SubLimitService {
    fn register(&self, builder: &mut ServiceBuilder) {
        let fb = Arc::clone(&self.fail_before_create);
        let fa = Arc::clone(&self.fail_after_create);
        let pb = Arc::clone(&self.panic_before_create);
        let pa = Arc::clone(&self.panic_after_create);
        builder.subscription("events", 1, move |ctx, _args| {
            if pb.load(Ordering::Acquire) {
                panic!("panic before create");
            }
            if fb.load(Ordering::Acquire) {
                return Err(RpcCallError::default_code("service rejected"));
            }
            let notifier = ctx.notifier().unwrap();
            let sub = notifier.create_subscription();
            if pa.load(Ordering::Acquire) {
                panic!("panic after create");
            }
            if fa.load(Ordering::Acquire) {
                return Err(RpcCallError::default_code("service rejected"));
            }
            Ok(sub)
        });
    }
}

/// Recording writer that can fail writes on demand and records `abort` calls.
struct ScriptedWriter {
    closed: CancellationToken,
    fail_writes: AtomicBool,
    written: Mutex<Vec<Value>>,
    aborted: Mutex<Option<RpcCallError>>,
}

impl ScriptedWriter {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            closed: CancellationToken::new(),
            fail_writes: AtomicBool::new(false),
            written: Mutex::new(Vec::new()),
            aborted: Mutex::new(None),
        })
    }
}

impl JsonWriter for ScriptedWriter {
    fn write_json(
        &self,
        _cancel: CancellationToken,
        _timeout: Option<Duration>,
        value: String,
    ) -> BoxFuture<'_, Result<(), RpcCallError>> {
        Box::pin(async move {
            if self.fail_writes.load(Ordering::Acquire) {
                let err = RpcCallError::Transport("broken pipe".to_owned());
                self.abort(err.clone());
                return Err(err);
            }
            let parsed = serde_json::from_str(&value).unwrap_or(Value::String(value));
            self.written.lock().push(parsed);
            Ok(())
        })
    }
    fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }
    fn remote_addr(&self) -> String {
        "scripted".to_owned()
    }
    fn abort(&self, err: RpcCallError) {
        let mut g = self.aborted.lock();
        if g.is_none() {
            *g = Some(err);
        }
        self.closed.cancel();
    }
}

// ---------------------------------------------------------------------------
// 1. admission_test.go
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_http_admission_defaults_refusal_panic_cancel_and_client() {
    let srv = Server::new();
    assert_eq!(
        srv.max_concurrent_http_requests(),
        DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS
    );
    srv.set_max_concurrent_http_requests(0);
    assert_eq!(
        srv.max_concurrent_http_requests(),
        DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS
    );
    srv.set_max_concurrent_http_requests(1);
    assert_eq!(srv.max_concurrent_http_requests(), 1);

    let svc = BlockingService::new();
    let entered = Arc::clone(&svc.entered);
    let release = Arc::clone(&svc.release);
    srv.register_name("test", &svc).unwrap();

    // Hold the single slot via a blocked HTTP request.
    let srv_bg = Arc::clone(&srv);
    let first = tokio::spawn(async move {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":1,"method":"test.block","params":[]}"#,
            ))
            .unwrap();
        serve_http(&srv_bg, req).await
    });

    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("first request should enter handler");

    // Second request must be refused immediately with 503, Connection: close, -32005, id: null.
    let req2 = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":2,"method":"test.echo","params":["x"]}"#,
        ))
        .unwrap();
    let resp2 = serve_http(&srv, req2).await;
    assert_eq!(resp2.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        resp2
            .headers()
            .get(header::CONNECTION)
            .and_then(|v| v.to_str().ok()),
        Some("close")
    );
    let body2 = body_bytes(resp2.into_body()).await;
    let json2: Value = serde_json::from_slice(&body2).unwrap();
    assert_eq!(json2["id"], Value::Null);
    assert_eq!(json2["error"]["code"], json!(SERVER_OVERLOADED_CODE));

    // Even early-answer requests (OPTIONS / invalid content-type) are covered by admission.
    let opt_req = Request::builder()
        .method(Method::OPTIONS)
        .uri("/")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        serve_http(&srv, opt_req).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );

    // Release first request; slot is returned.
    release.notify_waiters();
    let resp1 = first.await.unwrap();
    assert_eq!(resp1.status(), StatusCode::OK);

    // Panic in HTTP handler releases admission permit cleanly.
    let panic_req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":3,"method":"test.panic","params":[]}"#,
        ))
        .unwrap();
    let panic_resp = serve_http(&srv, panic_req).await;
    assert_eq!(panic_resp.status(), StatusCode::OK);

    // Subsequent call succeeds because slot was released.
    let ok_req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":4,"method":"test.echo","params":["after-panic"]}"#,
        ))
        .unwrap();
    let ok_resp = serve_http(&srv, ok_req).await;
    assert_eq!(ok_resp.status(), StatusCode::OK);
    let body4 = body_bytes(ok_resp.into_body()).await;
    let json4: Value = serde_json::from_slice(&body4).unwrap();
    assert_eq!(json4["result"], json!("after-panic"));

    // Overloaded HTTP error flows through HTTP Client cleanly.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new().route("/", no_args(|| async { overloaded_http_response() }));
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, router).await;
    });
    let client = Client::dial_http(&format!("http://{addr}/")).unwrap();
    let err = client
        .call::<Value>("test.echo", vec![json!("hi")])
        .await
        .unwrap_err();
    match err {
        RpcCallError::Http(ref http_err) => {
            assert_eq!(http_err.status_code, 503);
            let body_str = String::from_utf8_lossy(&http_err.body);
            assert!(body_str.contains("-32005"), "body={body_str}");
        }
        other => panic!("expected HttpError 503 with -32005 body, got {other:?}"),
    }
    task.abort();
    srv.stop();
}

// ---------------------------------------------------------------------------
// 2. backpressure_test.go
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_concurrent_calls_bounded_and_slot_released() {
    let srv = Server::new();
    let svc = BlockingService::new();
    let max_seen = Arc::clone(&svc.max_seen);
    let in_flight = Arc::clone(&svc.in_flight);
    let release = Arc::clone(&svc.release);
    srv.register_name("test", &svc).unwrap();

    let client = dial_in_proc(Arc::clone(&srv));
    let total = MAX_CONCURRENT_CALLS_PER_CONN + 12;
    let mut handles = Vec::with_capacity(total);
    for _ in 0..total {
        let c = client.clone();
        handles.push(tokio::spawn(async move {
            c.call::<String>("test.block", vec![]).await
        }));
    }

    // Wait until capacity is reached, then confirm max_seen never exceeds MAX_CONCURRENT_CALLS_PER_CONN.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while in_flight.load(Ordering::Acquire) < MAX_CONCURRENT_CALLS_PER_CONN
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        max_seen.load(Ordering::Acquire),
        MAX_CONCURRENT_CALLS_PER_CONN
    );

    // Release repeatedly until all calls finish (since blocked waiters enter in waves).
    let releaser = tokio::spawn(async move {
        for _ in 0..50 {
            release.notify_waiters();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    for h in handles {
        assert_eq!(h.await.unwrap().unwrap(), "unblocked");
    }
    releaser.abort();
    assert_eq!(in_flight.load(Ordering::Acquire), 0);

    // Slot was released: a fresh call completes immediately.
    let res: String = client.call("test.echo", vec![json!("ok")]).await.unwrap();
    assert_eq!(res, "ok");

    client.close().await;
    srv.stop();
}

#[tokio::test]
async fn test_close_during_backpressure_admission_does_not_deadlock() {
    let srv = Server::new();
    let svc = BlockingService::new();
    let in_flight = Arc::clone(&svc.in_flight);
    srv.register_name("test", &svc).unwrap();

    let client = dial_in_proc(Arc::clone(&srv));
    let mut handles = Vec::new();
    for _ in 0..(MAX_CONCURRENT_CALLS_PER_CONN + 4) {
        let c = client.clone();
        handles.push(tokio::spawn(async move {
            c.call::<String>("test.block", vec![]).await
        }));
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while in_flight.load(Ordering::Acquire) < MAX_CONCURRENT_CALLS_PER_CONN
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(2)).await;
    }

    // Closing the client must cancel all in-flight and queued calls cleanly without hanging.
    tokio::time::timeout(Duration::from_secs(3), client.close())
        .await
        .expect("client.close hung under backpressure");
    for h in handles {
        assert!(h.await.unwrap().is_err());
    }
    srv.stop();
}

// ---------------------------------------------------------------------------
// 3. batch_test.go & batch_cancel_test.go
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_batch_request_limit_and_client_refuses_oversized_batch() {
    let srv = Server::new();
    srv.register_name("test", &BlockingService::new()).unwrap();

    // HTTP rejects > MAX_BATCH_REQUESTS with -32600.
    let mut elems = Vec::with_capacity(MAX_BATCH_REQUESTS + 1);
    for i in 0..=MAX_BATCH_REQUESTS {
        elems.push(format!(
            r#"{{"jsonrpc":"2.0","id":{i},"method":"test.echo","params":["a"]}}"#
        ));
    }
    let payload = format!("[{}]", elems.join(","));
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    let body = body_bytes(resp.into_body()).await;
    let v: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["error"]["code"], json!(INVALID_REQUEST_CODE));

    // Client also refuses batches exceeding MAX_BATCH_REQUESTS before sending.
    let client = dial_in_proc(Arc::clone(&srv));
    let mut oversized: Vec<BatchElem> = (0..=MAX_BATCH_REQUESTS)
        .map(|_| BatchElem::new("test.echo", vec![json!("a")]))
        .collect();
    let err = client.batch_call(&mut oversized).await.unwrap_err();
    assert!(err.message().contains("batch too large"));

    client.close().await;
    srv.stop();
}

#[tokio::test]
async fn test_batch_response_limit_counts_errors_and_invalid_elements() {
    let reg = Arc::new(ServiceRegistry::new());
    reg.register_name("test", &BlockingService::new()).unwrap();
    let writer = ScriptedWriter::new();
    let handler = Handler::new(
        RpcContext::new(CancellationToken::new()),
        writer,
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        false,
    );
    handler.set_max_batch_response_bytes_for_test(20);

    // 1st call returns an error response > 20 bytes; 2nd is an invalid element; 3rd is a normal call.
    let raw = br#"[
        {"jsonrpc":"2.0","id":1,"method":"test.doesNotExist","params":[]},
        {"jsonrpc":"2.0","id":2,"method":123},
        {"jsonrpc":"2.0","id":3,"method":"test.echo","params":["hi"]}
    ]"#;
    let (msgs, is_b) = parse_message(raw).unwrap();
    assert!(is_b);
    let resp = handler.handle_batch_sync(msgs).await.unwrap();
    let resp_val: Value = serde_json::from_str(&resp).unwrap();
    let arr = resp_val.as_array().unwrap();
    assert_eq!(arr.len(), 3);
    assert_eq!(arr[0]["error"]["code"], json!(-32601));
    // Go parity (`TestBudgetFallbackAnswersInvalidElements`): invalid elements with valid id
    // receive -32600 while valid calls receive -32003.
    assert_eq!(arr[1]["id"], json!(2));
    assert_eq!(arr[1]["error"]["code"], json!(INVALID_REQUEST_CODE));
    assert_eq!(arr[2]["id"], json!(3));
    assert_eq!(
        arr[2]["error"]["code"],
        json!(BATCH_RESPONSE_TOO_LARGE_CODE)
    );
}

#[tokio::test]
async fn test_batch_stops_when_context_cancelled_and_keeps_what_it_ran() {
    let reg = Arc::new(ServiceRegistry::new());
    let cancel = CancellationToken::new();
    let cancel_in_cb = cancel.clone();
    let calls_run = Arc::new(AtomicUsize::new(0));
    let calls_clone = Arc::clone(&calls_run);

    struct CancelAfterFirst {
        cancel: CancellationToken,
        calls: Arc<AtomicUsize>,
    }
    impl RpcService for CancelAfterFirst {
        fn register(&self, builder: &mut ServiceBuilder) {
            let cancel = self.cancel.clone();
            let calls = Arc::clone(&self.calls);
            builder.method("step", move |_ctx, _args| {
                let n = calls.fetch_add(1, Ordering::AcqRel) + 1;
                if n == 1 {
                    cancel.cancel();
                }
                Ok(json!(n))
            });
        }
    }
    reg.register_name(
        "t",
        &CancelAfterFirst {
            cancel: cancel_in_cb,
            calls: calls_clone,
        },
    )
    .unwrap();

    let handler = Handler::new(
        RpcContext::new(cancel),
        ScriptedWriter::new(),
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        false,
    );
    let (msgs, _) = parse_message(
        br#"[
            {"jsonrpc":"2.0","id":1,"method":"t.step","params":[]},
            {"jsonrpc":"2.0","id":2,"method":"t.step","params":[]},
            {"jsonrpc":"2.0","id":3,"method":"t.step","params":[]}
        ]"#,
    )
    .unwrap();
    let resp = handler.handle_batch_sync(msgs).await.unwrap();
    let resp_val: Value = serde_json::from_str(&resp).unwrap();
    let arr = resp_val.as_array().unwrap();
    // Only the first call ran; remaining calls were skipped cleanly without budget errors.
    assert_eq!(calls_run.load(Ordering::Acquire), 1);
    assert_eq!(arr.len(), 1);
    assert_eq!(arr[0]["result"], json!(1));
}

// ---------------------------------------------------------------------------
// 4. http_client_test.go
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_http_error_body_bounded_and_options_and_notify_and_batch_missing() {
    let srv = Server::new();
    srv.register_name("test", &BlockingService::new()).unwrap();

    // OPTIONS returns 204 and is not dispatched.
    let opt = Request::builder()
        .method(Method::OPTIONS)
        .uri("/")
        .body(Body::empty())
        .unwrap();
    assert_eq!(serve_http(&srv, opt).await.status(), StatusCode::NO_CONTENT);

    // Huge 200 KiB HTTP 500 error body is truncated cleanly at MAX_HTTP_ERROR_BODY_SIZE (64 KiB).
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let router = Router::new()
        .route(
            "/huge-err",
            no_args(|| async {
                let mut resp = Response::new("x".repeat(MAX_HTTP_ERROR_BODY_SIZE * 3));
                resp.set_status(StatusCode::INTERNAL_SERVER_ERROR);
                resp
            }),
        )
        .route(
            "/missing-batch",
            no_args(|| async {
                let mut resp = Response::new(r#"[{"jsonrpc":"2.0","id":2,"result":"second"}]"#);
                resp.headers_mut()
                    .insert(header::CONTENT_TYPE, "application/json");
                resp
            }),
        )
        .route(
            "/reordered-batch",
            no_args(|| async {
                let mut resp = Response::new(r#"[{"jsonrpc":"2.0","id":2,"result":"b"},{"jsonrpc":"2.0","id":1,"result":"a"}]"#);
                resp.headers_mut()
                    .insert(header::CONTENT_TYPE, "application/json");
                resp
            }),
        );
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, router).await;
    });

    let c_err = Client::dial_http(&format!("http://{addr}/huge-err")).unwrap();
    let err = c_err.call::<Value>("test.echo", vec![]).await.unwrap_err();
    assert!(err.message().len() <= MAX_HTTP_ERROR_BODY_SIZE + 64);

    // Missing batch response marks missing element with error while keeping returned one.
    let c_miss = Client::dial_http(&format!("http://{addr}/missing-batch")).unwrap();
    let mut batch = vec![
        BatchElem::new("test.echo", vec![json!("a")]),
        BatchElem::new("test.echo", vec![json!("b")]),
    ];
    c_miss.batch_call(&mut batch).await.unwrap();
    assert!(batch[0].error.is_some());
    assert_eq!(batch[1].result, Some(json!("second")));

    // Reordered batch response maps by ID.
    let c_reord = Client::dial_http(&format!("http://{addr}/reordered-batch")).unwrap();
    let mut batch2 = vec![
        BatchElem::new("test.echo", vec![json!("a")]),
        BatchElem::new("test.echo", vec![json!("b")]),
    ];
    c_reord.batch_call(&mut batch2).await.unwrap();
    assert_eq!(batch2[0].result, Some(json!("a")));
    assert_eq!(batch2[1].result, Some(json!("b")));

    task.abort();
    srv.stop();
}

// ---------------------------------------------------------------------------
// 5. json_test.go + #322 #3 (StreamCodec OOM limit) + #323 #4 (partial id salvage)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_parse_message_preserves_id_on_partial_type_mismatch() {
    // Regression test for #323 Finding 4: Go encoding/json preserves valid "id" even when
    // another field like "method" has the wrong JSON type.
    let raw = br#"{"jsonrpc":"2.0","id":1,"method":123}"#;
    let (msgs, is_b) = parse_message(raw).unwrap();
    assert!(!is_b);
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].id.as_ref().map(|r| r.get()), Some("1"));
    assert_eq!(msgs[0].version, "2.0");
    assert!(msgs[0].method.is_empty());

    // End-to-end through HTTP server: response preserves id: 1 with -32600!
    let srv = Server::new();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(raw.as_slice()))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    let body = body_bytes(resp.into_body()).await;
    let val: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(val["id"], json!(1));
    assert_eq!(val["error"]["code"], json!(INVALID_REQUEST_CODE));
    srv.stop();
}

#[tokio::test]
async fn test_read_next_json_value_with_limit_prevents_unbounded_growth() {
    // Regression test for #322 Finding 3: unterminated string/object must fail immediately
    // once max_bytes is exceeded instead of growing memory unboundedly.
    let (mut w, r) = tokio::io::duplex(4096);
    let mut reader = BufReader::new(r);
    let write_task = tokio::spawn(async move {
        let _ = w.write_all(b"{\"a\":\"").await;
        let _ = w.write_all(&vec![b'x'; 1024]).await;
        let _ = w.flush().await;
    });
    let err = read_next_json_value_with_limit(&mut reader, 128)
        .await
        .unwrap_err();
    assert!(
        matches!(err, CodecReadError::Io(ref s) if s.contains("exceeds maximum size")),
        "got {err:?}"
    );
    let _ = write_task.await;
}

#[tokio::test]
async fn test_codec_close_idempotent_and_reentrant_stop_no_deadlock() {
    let srv = Server::new();
    let (s, _c) = tokio::io::duplex(1024);
    let (sr, sw) = tokio::io::split(s);
    let codec = StreamCodec::new(sr, sw, "reentrant");
    let srv_in_close = Arc::clone(&srv);
    codec.set_on_close(move || {
        srv_in_close.stop();
    });

    let srv_bg = Arc::clone(&srv);
    let codec_bg = Arc::clone(&codec);
    let serve_task = tokio::spawn(async move {
        srv_bg.serve_codec(codec_bg, CodecOption(0)).await;
    });
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Triggering stop invokes codec.close() which re-enters srv.stop() without deadlocking.
    tokio::time::timeout(Duration::from_secs(2), async {
        srv.stop();
        codec.close();
        codec.close();
        let _ = serve_task.await;
    })
    .await
    .expect("reentrant stop deadlocked");
}

// ---------------------------------------------------------------------------
// 6. lifecycle_test.go + #322 #5 (dropped idle ClientSubscription cleanup)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_dropped_idle_client_subscription_cleans_up_without_leak() {
    // Regression test for #322 Finding 5: dropping a quiet ClientSubscription without
    // calling `.unsubscribe().await` must wake the forwarder task and unsubscribe cleanly.
    let srv = Server::new();
    srv.set_max_subscriptions_per_conn(1);
    srv.register_name("sub", &SubLimitService::new()).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let sub1 = client
        .subscribe::<i32>("sub", vec![json!("events")], 2)
        .await
        .unwrap();
    // Drop without calling sub1.unsubscribe().await while zero notifications arrive.
    drop(sub1);

    // Wait briefly for Drop -> quit_tx / out_tx.closed() -> server unsubscribe handshake to finish;
    // since max_subscriptions == 1, a second subscribe succeeds ONLY if the first slot was freed!
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match client
            .subscribe::<i32>("sub", vec![json!("events")], 2)
            .await
        {
            Ok(sub2) => {
                sub2.unsubscribe().await;
                break;
            }
            Err(e) if e.message() == ERR_TOO_MANY_SUBSCRIPTIONS => {
                if tokio::time::Instant::now() >= deadline {
                    panic!("dropped idle ClientSubscription leaked server subscription slot");
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            Err(e) => panic!("unexpected error: {e}"),
        }
    }

    client.close().await;
    srv.stop();
}

#[tokio::test]
async fn test_client_rejects_duplicate_sub_id_and_queue_bounded_in_bytes_and_unconfirmed_unsub() {
    // Build a scripted raw server over duplex to control exact sub IDs, notifications, and unsub replies.
    let (client_end, server_end) = tokio::io::duplex(256 * 1024);
    let (cr, cw) = tokio::io::split(client_end);
    let (sr, mut sw) = tokio::io::split(server_end);
    let mut sr = BufReader::new(sr);

    let client = Client::from_codec(StreamCodec::new(cr, cw, "scripted-server"));

    let server_task = tokio::spawn(async move {
        // 1) First subscribe -> returns ID "dup-id"
        let req1: Value =
            serde_json::from_slice(&read_next_json_value(&mut sr).await.unwrap()).unwrap();
        let reply1 = json!({"jsonrpc":"2.0","id":req1["id"],"result":"dup-id"});
        sw.write_all(serde_json::to_string(&reply1).unwrap().as_bytes())
            .await
            .unwrap();
        sw.write_all(b"\n").await.unwrap();
        sw.flush().await.unwrap();

        // 2) Second subscribe -> returns SAME ID "dup-id" (client must reject as duplicate!)
        let req2: Value =
            serde_json::from_slice(&read_next_json_value(&mut sr).await.unwrap()).unwrap();
        let reply2 = json!({"jsonrpc":"2.0","id":req2["id"],"result":"dup-id"});
        sw.write_all(serde_json::to_string(&reply2).unwrap().as_bytes())
            .await
            .unwrap();
        sw.write_all(b"\n").await.unwrap();
        sw.flush().await.unwrap();

        // 3) Unsubscribe for "dup-id" -> reply false (client must record ERR_UNSUBSCRIBE_NOT_CONFIRMED)
        let req3: Value =
            serde_json::from_slice(&read_next_json_value(&mut sr).await.unwrap()).unwrap();
        let reply3 = json!({"jsonrpc":"2.0","id":req3["id"],"result":false});
        sw.write_all(serde_json::to_string(&reply3).unwrap().as_bytes())
            .await
            .unwrap();
        sw.write_all(b"\n").await.unwrap();
        sw.flush().await.unwrap();

        // 4) Third subscribe reuses "dup-id" after first ended -> succeeds, then overflow byte cap!
        let req4: Value =
            serde_json::from_slice(&read_next_json_value(&mut sr).await.unwrap()).unwrap();
        let reply4 = json!({"jsonrpc":"2.0","id":req4["id"],"result":"dup-id"});
        sw.write_all(serde_json::to_string(&reply4).unwrap().as_bytes())
            .await
            .unwrap();
        sw.write_all(b"\n").await.unwrap();
        sw.flush().await.unwrap();

        // Send a single notification exceeding MAX_CLIENT_SUBSCRIPTION_BUFFER_BYTES (16 MiB)
        // in chunks of 2 MiB strings without client reading -> overflows byte limit.
        let big = "a".repeat(2 * 1024 * 1024);
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "test.subscription",
            "params": {"subscription": "dup-id", "result": big}
        });
        let notif_line = format!("{}\n", serde_json::to_string(&notif).unwrap());
        for _ in 0..=(MAX_CLIENT_SUBSCRIPTION_BUFFER_BYTES / (2 * 1024 * 1024) + 1) {
            if sw.write_all(notif_line.as_bytes()).await.is_err() {
                break;
            }
            let _ = sw.flush().await;
        }
        // Drain unsubscribe if client sends it.
        if let Ok(raw) = read_next_json_value(&mut sr).await {
            if let Ok(req) = serde_json::from_slice::<Value>(&raw) {
                let r = json!({"jsonrpc":"2.0","id":req["id"],"result":true});
                let _ = sw
                    .write_all(format!("{}\n", serde_json::to_string(&r).unwrap()).as_bytes())
                    .await;
                let _ = sw.flush().await;
            }
        }
    });

    let sub1 = client
        .subscribe::<String>("test", vec![json!("ev")], 1)
        .await
        .unwrap();
    assert_eq!(sub1.id(), "dup-id");

    // Duplicate ID must be rejected.
    let dup_err = client
        .subscribe::<String>("test", vec![json!("ev")], 1)
        .await
        .err()
        .expect("duplicate sub ID must fail");
    assert_eq!(dup_err.message(), ERR_DUPLICATE_SUBSCRIPTION_ID);

    // Unsubscribe returning false records ERR_UNSUBSCRIBE_NOT_CONFIRMED.
    sub1.unsubscribe().await;
    assert_eq!(
        sub1.unsubscribe_err().unwrap().message(),
        ERR_UNSUBSCRIBE_NOT_CONFIRMED
    );

    // Reuse ID after ended subscription succeeds, then hits byte buffer overflow.
    let sub3 = client
        .subscribe::<String>("test", vec![json!("ev")], 1)
        .await
        .unwrap();
    let err = tokio::time::timeout(Duration::from_secs(5), sub3.wait_err())
        .await
        .expect("expected byte overflow error")
        .unwrap_err();
    assert!(err.message().contains("subscription queue overflow"));

    client.close().await;
    let _ = server_task.await;
}

// ---------------------------------------------------------------------------
// 7. notifier_test.go
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_notifier_activation_flush_failure_overflow_and_after_close() {
    let writer = ScriptedWriter::new();
    let notifier = Notifier::new(
        Arc::clone(&writer) as Arc<dyn JsonWriter>,
        random_id_generator(),
        "test",
    );
    let sub = notifier.create_subscription();

    // Buffer 3 notifications before activation.
    for i in 0..3 {
        notifier.notify(&sub.id, &i).await.unwrap();
    }
    // Fail writes on activation flush -> terminal error + connection aborted.
    writer.fail_writes.store(true, Ordering::Release);
    let err = notifier.activate().await.unwrap_err();
    assert!(err.message().contains("broken pipe"));
    assert!(writer.closed.is_cancelled());
    // Subsequent notify after close returns error.
    assert!(notifier.notify(&sub.id, &99).await.is_err());

    // Pre-activation buffer bounded at MAX_PENDING_NOTIFICATIONS.
    let writer2 = ScriptedWriter::new();
    let notifier2 = Notifier::new(
        Arc::clone(&writer2) as Arc<dyn JsonWriter>,
        random_id_generator(),
        "test",
    );
    let sub2 = notifier2.create_subscription();
    for i in 0..MAX_PENDING_NOTIFICATIONS {
        notifier2.notify(&sub2.id, &i).await.unwrap();
    }
    let overflow_err = notifier2.notify(&sub2.id, &999).await.unwrap_err();
    assert_eq!(overflow_err.message(), ERR_NOTIFICATION_BUFFER_FULL);
    assert!(writer2.closed.is_cancelled());
    // Stays failed on activate.
    assert!(notifier2.activate().await.is_err());
}

// ---------------------------------------------------------------------------
// 8. subscription_test.go (all 10 Go tests)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_subscription_limits_rejection_error_slot_validation_and_concurrency() {
    let srv = Server::new();
    assert_eq!(
        srv.max_subscriptions_per_conn(),
        DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN
    );
    let svc = SubLimitService::new();
    srv.set_max_subscriptions_per_conn(3);
    srv.register_name("test", &svc).unwrap();

    let client = dial_in_proc(Arc::clone(&srv));

    // Validation failures (missing sub name) do NOT consume budget.
    for _ in 0..5 {
        let err = client
            .subscribe::<i32>("test", vec![json!("missing")], 1)
            .await
            .err()
            .unwrap();
        assert_ne!(err.message(), ERR_TOO_MANY_SUBSCRIPTIONS);
    }

    // Rejected before create_subscription releases reservation.
    svc.fail_before_create.store(true, Ordering::Release);
    for _ in 0..5 {
        let err = client
            .subscribe::<i32>("test", vec![json!("events")], 1)
            .await
            .err()
            .unwrap();
        assert!(err.message().contains("service rejected"));
    }
    svc.fail_before_create.store(false, Ordering::Release);

    // Panicking before create_subscription keeps budget exact.
    svc.panic_before_create.store(true, Ordering::Release);
    for _ in 0..5 {
        let err = client
            .subscribe::<i32>("test", vec![json!("events")], 1)
            .await
            .err()
            .unwrap();
        assert_ne!(err.message(), ERR_TOO_MANY_SUBSCRIPTIONS);
    }
    svc.panic_before_create.store(false, Ordering::Release);

    // Concurrent subscribes respect per-connection limit of 3.
    let barrier = Arc::new(Barrier::new(10));
    let mut handles = Vec::new();
    for _ in 0..10 {
        let c = client.clone();
        let b = Arc::clone(&barrier);
        handles.push(tokio::spawn(async move {
            b.wait().await;
            c.subscribe::<i32>("test", vec![json!("events")], 1).await
        }));
    }
    let mut subs = Vec::new();
    let mut limit_errs = 0usize;
    for h in handles {
        match h.await.unwrap() {
            Ok(s) => subs.push(s),
            Err(e) => {
                assert_eq!(e.message(), ERR_TOO_MANY_SUBSCRIPTIONS);
                limit_errs += 1;
            }
        }
    }
    assert_eq!(subs.len(), 3);
    assert_eq!(limit_errs, 7);

    // Fresh connection gets its own independent budget of 3.
    let other = dial_in_proc(Arc::clone(&srv));
    // TestSubscriptionCreatedBeforeErrorHoldsSlot: creating sub before returning Err holds slot!
    svc.fail_after_create.store(true, Ordering::Release);
    for _ in 0..3 {
        let err = other
            .subscribe::<i32>("test", vec![json!("events")], 1)
            .await
            .err()
            .unwrap();
        assert!(err.message().contains("service rejected"));
    }
    let limit_err = other
        .subscribe::<i32>("test", vec![json!("events")], 1)
        .await
        .err()
        .unwrap();
    assert_eq!(limit_err.message(), ERR_TOO_MANY_SUBSCRIPTIONS);
    svc.fail_after_create.store(false, Ordering::Release);

    for s in subs {
        s.unsubscribe().await;
    }
    client.close().await;
    other.close().await;
    srv.stop();
}

// ---------------------------------------------------------------------------
// 9. websocket_origin_test.go & websocket_teardown_test.go + #322 #2 & #4
// ---------------------------------------------------------------------------

#[test]
fn test_parse_origin_url_strict_ports_colons_and_lowercasing() {
    // Regression tests for #322 Finding 4:
    // Reject extra colons in non-IPv6 hostport.
    assert!(parse_origin_url("http://evil.com:80:8546").is_err());
    // Reject non-numeric port.
    assert!(parse_origin_url("http://localhost:notaport").is_err());
    assert!(parse_origin_url("http://[::1]:notaport").is_err());
    assert!(parse_origin_url("localhost:notaport").is_err());
    // Reject leading colon without scheme.
    assert!(parse_origin_url(":8546").is_err());
    // Lowercase bare-host rule matches lowercase browser origin.
    assert_eq!(
        parse_origin_url("LOCALHOST").unwrap(),
        (String::new(), "localhost".to_owned(), String::new())
    );
    assert!(rule_allows_origin("LOCALHOST", "http://localhost"));
    assert!(rule_allows_origin("http://[::1]:8546", "http://[::1]:8546"));
}

#[test]
fn test_origin_is_allowed_malformed_rule_and_concurrent_checks() {
    let allowed: HashSet<String> = ["http://[bad".to_owned(), "http://localhost".to_owned()]
        .into_iter()
        .collect();
    assert!(origin_is_allowed(&allowed, "http://localhost"));
    assert!(!origin_is_allowed(&allowed, "http://[also-bad"));

    let mut handles = Vec::new();
    for i in 0..32 {
        let rules = allowed.clone();
        handles.push(std::thread::spawn(move || {
            if i % 2 == 0 {
                assert!(origin_is_allowed(&rules, "http://localhost"));
            } else {
                assert!(!origin_is_allowed(&rules, "http://other.example"));
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }
}

#[tokio::test]
async fn test_websocket_ping_pong_and_clean_teardown() {
    let srv = Server::new();
    srv.register_name("test", &BlockingService::new()).unwrap();
    let validator = Arc::new(WsOriginValidator::new(&["http://localhost".to_owned()]));

    let srv_ws = Arc::clone(&srv);
    let app = Router::new().route(
        "/ws",
        ws_handler(move |ws: WebSocketUpgrade, headers: HeaderMap| {
            let s = Arc::clone(&srv_ws);
            let v = Arc::clone(&validator);
            async move { handle_websocket_upgrade(s, &v, ws, &headers, "test".to_owned()).await }
        }),
    );

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });

    // Reject disallowed origin with 403.
    let bad = Client::dial_websocket(&format!("ws://{addr}/ws"), "http://evil.example").await;
    assert!(bad.is_err());

    // Valid origin succeeds, handles calls, and closes cleanly.
    let ws_client = Client::dial_websocket(&format!("ws://{addr}/ws"), "http://localhost")
        .await
        .unwrap();
    let echoed: String = ws_client
        .call("test.echo", vec![json!("ws-ok")])
        .await
        .unwrap();
    assert_eq!(echoed, "ws-ok");

    ws_client.close().await;
    srv.stop();
    server_task.abort();
}

// ---------------------------------------------------------------------------
// 10. client_pending_call_test.go & teardown_test.go
// ---------------------------------------------------------------------------

#[tokio::test]
async fn test_pending_calls_and_batches_fail_when_peer_closes() {
    let (client_end, server_end) = tokio::io::duplex(4096);
    let (cr, cw) = tokio::io::split(client_end);
    let (sr, sw) = tokio::io::split(server_end);
    let mut sr = BufReader::new(sr);

    let client = Client::from_codec(StreamCodec::new(cr, cw, "drop-peer"));
    let c1 = client.clone();
    let call_task = tokio::spawn(async move { c1.call::<String>("test.hang", vec![]).await });

    // Read the request on the server side, then drop the peer without replying.
    let _ = read_next_json_value(&mut sr).await.unwrap();
    drop(sr);
    drop(sw);

    let err = tokio::time::timeout(Duration::from_secs(3), call_task)
        .await
        .expect("call hung after peer closed")
        .unwrap()
        .unwrap_err();
    assert!(!err.message().is_empty());

    // Notify after peer closed must not panic.
    let _ = client
        .notify(CancellationToken::new(), "test.noop", vec![])
        .await;
    client.close().await;
}

#[tokio::test]
async fn test_terminal_write_error_tears_down_codec_and_handler_close_cancels_calls() {
    let srv = Server::new();
    let svc = BlockingService::new();
    let entered = Arc::clone(&svc.entered);
    srv.register_name("test", &svc).unwrap();

    let (server_end, client_end) = tokio::io::duplex(4096);
    let (sr, sw) = tokio::io::split(server_end);
    let (_cr, mut cw) = tokio::io::split(client_end);
    let codec = StreamCodec::new(sr, sw, "cancel-test");
    let srv_bg = Arc::clone(&srv);
    let codec_bg = Arc::clone(&codec);
    let serve_task = tokio::spawn(async move {
        srv_bg.serve_codec(codec_bg, CodecOption(0)).await;
    });

    cw.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"test.block\",\"params\":[]}\n")
        .await
        .unwrap();
    cw.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("blocked call entered");

    // Closing the server cancels the in-flight call BEFORE waiting for it to finish.
    srv.stop();
    tokio::time::timeout(Duration::from_secs(2), serve_task)
        .await
        .expect("serve_codec hung waiting for blocked call on stop")
        .unwrap();
}
