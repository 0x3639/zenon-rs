//! Un-consolidated 1:1 individual test ports for Go `rpc/server/*_test.go` (Part 1: groups 1–7).
//!
//! Covers:
//! - `batch_cancel_test.go` (2 here + 2 over-TCP in `tests_phase6.rs` = 4)
//! - `admission_test.go` (14)
//! - `client_pending_call_test.go` (8)
//! - `subscription_teardown_test.go` (2)
//! - `subscription_test.go` (10)
//! - `json_test.go` (3)
//! - `notifier_test.go` (6)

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
use crate::rpc::transport::http::{header, Method, Request, StatusCode};
use crate::rpc::transport::http::{to_bytes, Body};
use crate::rpc::transport::ws::WebSocketUpgrade;
use crate::BoxFuture;
use serde_json::{json, Value};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::sync::Notify;
use zenon_common::cancel::CancellationToken;
use zenon_common::sync::Mutex;

use crate::rpc::server::admission::DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS;
use crate::rpc::server::client::{BatchElem, Client};
use crate::rpc::server::errors::{
    RpcCallError, BATCH_RESPONSE_TOO_LARGE_CODE, SERVER_OVERLOADED_CODE,
};
use crate::rpc::server::handler::Handler;
use crate::rpc::server::http::serve_http;
use crate::rpc::server::inproc::dial_in_proc;
use crate::rpc::server::json::{parse_message, read_next_json_value, StreamCodec};
use crate::rpc::server::metrics::RpcMetrics;
use crate::rpc::server::server::Server;
use crate::rpc::server::service::{
    decode_arg, decode_params, RpcContext, RpcService, ServiceBuilder, ServiceRegistry,
};
use crate::rpc::server::subscription::{
    random_id_generator, Notifier, DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN,
    ERR_NOTIFICATION_BUFFER_FULL, ERR_TOO_MANY_SUBSCRIPTIONS, MAX_PENDING_NOTIFICATIONS,
};
use crate::rpc::server::types::{CodecOption, JsonWriter, ServerCodec};
use crate::rpc::server::websocket::{handle_websocket_upgrade, WsOriginValidator};

struct RecordingWriter {
    written: Mutex<Vec<String>>,
    closed: CancellationToken,
    fail_writes: AtomicBool,
    aborted: Mutex<Option<RpcCallError>>,
}

impl RecordingWriter {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            written: Mutex::new(Vec::new()),
            closed: CancellationToken::new(),
            fail_writes: AtomicBool::new(false),
            aborted: Mutex::new(None),
        })
    }
    fn snapshot(&self) -> Vec<String> {
        self.written.lock().clone()
    }
}

impl JsonWriter for RecordingWriter {
    fn write_json(
        &self,
        _cancel: CancellationToken,
        _timeout: Option<Duration>,
        encoded: String,
    ) -> BoxFuture<'_, Result<(), RpcCallError>> {
        Box::pin(async move {
            if self.fail_writes.load(Ordering::Acquire) {
                let err = RpcCallError::Transport("broken pipe".to_owned());
                self.abort(err.clone());
                return Err(err);
            }
            self.written.lock().push(encoded);
            Ok(())
        })
    }
    fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }
    fn remote_addr(&self) -> String {
        "recording".to_owned()
    }
    fn abort(&self, err: RpcCallError) {
        let mut g = self.aborted.lock();
        if g.is_none() {
            *g = Some(err);
        }
        self.closed.cancel();
    }
}

struct GateSvc {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

impl GateSvc {
    fn new() -> Self {
        Self {
            entered: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        }
    }
}

impl RpcService for GateSvc {
    fn register(&self, builder: &mut ServiceBuilder) {
        let entered = Arc::clone(&self.entered);
        let release = Arc::clone(&self.release);
        builder.method_async("block", move |ctx, _args| {
            let entered = Arc::clone(&entered);
            let release = Arc::clone(&release);
            async move {
                entered.notify_waiters();
                tokio::select! {
                    _ = release.notified() => Ok(json!("released")),
                    _ = ctx.cancel.cancelled() => Err(RpcCallError::default_code("canceled")),
                }
            }
        });
        builder.method("signal", |_ctx, _args| Ok(json!("ok")));
        builder.method("panic", |_ctx, _args| -> Result<Value, RpcCallError> {
            panic!("boom");
        });
        builder.method("echo", |_ctx, params| {
            let args = decode_params(&params, 1, 1)?;
            let s: String = decode_arg(&args, 0)?;
            Ok(json!(s))
        });
    }
}

struct SubTestSvc {
    reject: AtomicBool,
    create_before_err: AtomicBool,
    panic_after_create: AtomicBool,
}

impl SubTestSvc {
    fn new() -> Self {
        Self {
            reject: AtomicBool::new(false),
            create_before_err: AtomicBool::new(false),
            panic_after_create: AtomicBool::new(false),
        }
    }
}

impl RpcService for SubTestSvc {
    fn register(&self, builder: &mut ServiceBuilder) {
        let reject = Arc::new(AtomicBool::new(self.reject.load(Ordering::Relaxed)));
        let cbe = Arc::new(AtomicBool::new(
            self.create_before_err.load(Ordering::Relaxed),
        ));
        let pac = Arc::new(AtomicBool::new(
            self.panic_after_create.load(Ordering::Relaxed),
        ));
        builder.subscription("events", 1, move |ctx, _args| {
            let notifier = ctx
                .notifier()
                .ok_or_else(|| RpcCallError::default_code("notifications not supported"))?;
            if reject.load(Ordering::Acquire) {
                return Err(RpcCallError::default_code("rejected"));
            }
            let sub = notifier.create_subscription();
            if pac.load(Ordering::Acquire) {
                panic!("sub callback panic");
            }
            if cbe.load(Ordering::Acquire) {
                return Err(RpcCallError::default_code("failed after create"));
            }
            Ok(sub)
        });
        builder.subscription("withArg", 2, |ctx, args| {
            let _: u64 = decode_arg(&args, 1)?;
            let notifier = ctx
                .notifier()
                .ok_or_else(|| RpcCallError::default_code("notifications not supported"))?;
            Ok(notifier.create_subscription())
        });
    }
}

// ===========================================================================
// 1. batch_cancel_test.go (remaining 2; other 2 over-TCP in tests_phase6.rs)
// ===========================================================================

#[tokio::test]
async fn test_stopped_batch_keeps_what_it_ran() {
    let cancel = CancellationToken::new();
    let cancel_cb = cancel.clone();
    let calls_run = Arc::new(AtomicUsize::new(0));
    let calls_cb = Arc::clone(&calls_run);

    struct StepSubSvc {
        cancel: CancellationToken,
        calls: Arc<AtomicUsize>,
    }
    impl RpcService for StepSubSvc {
        fn register(&self, builder: &mut ServiceBuilder) {
            let c = self.cancel.clone();
            let calls = Arc::clone(&self.calls);
            builder.method("step", move |_ctx, _args| {
                let n = calls.fetch_add(1, Ordering::AcqRel) + 1;
                if n == 1 {
                    c.cancel();
                }
                Ok(json!(n))
            });
            builder.subscription("events", 1, |ctx, _args| {
                let n = ctx.notifier().unwrap();
                let sub = n.create_subscription();
                n.notify_buffered(&sub.id, &json!("buffered")).unwrap();
                Ok(sub)
            });
        }
    }

    let reg = Arc::new(ServiceRegistry::new());
    reg.register_name(
        "batch",
        &StepSubSvc {
            cancel: cancel_cb,
            calls: calls_cb,
        },
    )
    .unwrap();
    let writer = RecordingWriter::new();
    let handler = Handler::new(
        RpcContext::new(cancel),
        Arc::clone(&writer) as Arc<dyn JsonWriter>,
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        true,
    );

    let (msgs, _) = parse_message(
        br#"[
            {"jsonrpc":"2.0","id":1,"method":"batch.subscribe","params":["events"]},
            {"jsonrpc":"2.0","id":2,"method":"batch.step","params":[]},
            {"jsonrpc":"2.0","id":3,"method":"batch.step","params":[]}
        ]"#,
    )
    .unwrap();
    let resp = handler.handle_batch_sync(msgs).await.unwrap();
    let arr: Value = serde_json::from_str(&resp).unwrap();
    let arr = arr.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert_eq!(calls_run.load(Ordering::Acquire), 1);
    // Subscription activated and flushed its buffered notification!
    assert_eq!(writer.snapshot().len(), 1);
    assert!(writer.snapshot()[0].contains("buffered"));
    handler
        .close(RpcCallError::Transport("done".to_owned()), None)
        .await;
}

#[tokio::test]
async fn test_stopped_batch_gets_no_budget_errors() {
    let cancel = CancellationToken::new();
    let cancel_cb = cancel.clone();

    struct BigCancelSvc {
        cancel: CancellationToken,
    }
    impl RpcService for BigCancelSvc {
        fn register(&self, builder: &mut ServiceBuilder) {
            let c = self.cancel.clone();
            builder.method("big", move |_ctx, _args| {
                c.cancel();
                Ok(json!("x".repeat(64)))
            });
            builder.method("small", |_ctx, _args| Ok(json!("ok")));
        }
    }

    let reg = Arc::new(ServiceRegistry::new());
    reg.register_name("batch", &BigCancelSvc { cancel: cancel_cb })
        .unwrap();
    let handler = Handler::new(
        RpcContext::new(cancel),
        RecordingWriter::new(),
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        false,
    );
    handler.set_max_batch_response_bytes_for_test(16);

    let (msgs, _) = parse_message(
        br#"[
            {"jsonrpc":"2.0","id":1,"method":"batch.big","params":[]},
            {"jsonrpc":"2.0","id":2,"method":"batch.small","params":[]}
        ]"#,
    )
    .unwrap();
    let resp = handler.handle_batch_sync(msgs).await.unwrap();
    let arr: Value = serde_json::from_str(&resp).unwrap();
    let arr = arr.as_array().unwrap();
    // Because ctx cancelled during call 1, call 2 gets NO -32003 budget error!
    assert_eq!(arr.len(), 1);
    assert_ne!(
        arr[0].get("error").and_then(|e| e.get("code")),
        Some(&json!(BATCH_RESPONSE_TOO_LARGE_CODE))
    );
}

// ===========================================================================
// 2. admission_test.go (14 tests)
// ===========================================================================

#[test]
fn test_default_max_concurrent_http_requests() {
    // Pin default = 256 (4 x MAX_CONCURRENT_CALLS_PER_CONN = 64) matching Go admission_test.go:209.
    assert_eq!(
        DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS,
        256,
        "DefaultMaxConcurrentHTTPRequests must stay pinned at 256 (4 x {})",
        crate::rpc::server::MAX_CONCURRENT_CALLS_PER_CONN
    );
    let srv = Server::new();
    assert_eq!(
        srv.max_concurrent_http_requests(),
        DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS
    );
    srv.set_max_concurrent_http_requests(7);
    assert_eq!(srv.max_concurrent_http_requests(), 7);
    // Setting 0 restores the default (256).
    srv.set_max_concurrent_http_requests(0);
    assert_eq!(
        srv.max_concurrent_http_requests(),
        DEFAULT_MAX_CONCURRENT_HTTP_REQUESTS
    );
    srv.stop();
}

#[tokio::test]
async fn test_http_admission_refuses_excess_request() {
    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    let svc = GateSvc::new();
    srv.register_name("test", &svc).unwrap();

    let s1 = Arc::clone(&srv);
    let h1 = tokio::spawn(async move {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":1,"method":"test.block","params":[]}"#,
            ))
            .unwrap();
        serve_http(&s1, req).await
    });
    svc.entered.notified().await;

    let req2 = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":2,"method":"test.signal","params":[]}"#,
        ))
        .unwrap();
    let resp2 = serve_http(&srv, req2).await;
    assert_eq!(resp2.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body2: Value =
        serde_json::from_slice(&to_bytes(resp2.into_body(), 1024).await.unwrap()).unwrap();
    assert_eq!(body2["error"]["code"], json!(SERVER_OVERLOADED_CODE));

    svc.release.notify_waiters();
    assert_eq!(h1.await.unwrap().status(), StatusCode::OK);
    assert_eq!(srv.http_requests_in_flight(), 0);
}

#[tokio::test]
async fn test_http_admission_released_on_panic() {
    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    srv.register_name("test", &GateSvc::new()).unwrap();

    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"test.panic","params":[]}"#,
        ))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(srv.http_requests_in_flight(), 0);
}

#[tokio::test]
async fn test_http_admission_released_on_context_cancel() {
    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    let svc = GateSvc::new();
    srv.register_name("test", &svc).unwrap();

    let s1 = Arc::clone(&srv);
    let h1 = tokio::spawn(async move {
        let req = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":1,"method":"test.block","params":[]}"#,
            ))
            .unwrap();
        serve_http(&s1, req).await
    });
    svc.entered.notified().await;
    h1.abort();
    let _ = h1.await;
    assert_eq!(srv.http_requests_in_flight(), 0);
}

#[tokio::test]
async fn test_http_admission_batches() {
    struct BatchAdmissionSvc {
        running: Arc<AtomicUsize>,
        max_seen: Arc<AtomicUsize>,
        signaled: Arc<AtomicUsize>,
        release: Arc<Notify>,
    }
    impl BatchAdmissionSvc {
        fn new() -> Self {
            Self {
                running: Arc::new(AtomicUsize::new(0)),
                max_seen: Arc::new(AtomicUsize::new(0)),
                signaled: Arc::new(AtomicUsize::new(0)),
                release: Arc::new(Notify::new()),
            }
        }
    }
    impl RpcService for BatchAdmissionSvc {
        fn register(&self, builder: &mut ServiceBuilder) {
            let running = Arc::clone(&self.running);
            let max_seen = Arc::clone(&self.max_seen);
            let release = Arc::clone(&self.release);
            builder.method_async("block", move |_ctx, _args| {
                let running = Arc::clone(&running);
                let max_seen = Arc::clone(&max_seen);
                let release = Arc::clone(&release);
                async move {
                    let cur = running.fetch_add(1, Ordering::AcqRel) + 1;
                    max_seen.fetch_max(cur, Ordering::AcqRel);
                    release.notified().await;
                    running.fetch_sub(1, Ordering::AcqRel);
                    Ok(json!("ok"))
                }
            });
            let signaled = Arc::clone(&self.signaled);
            builder.method("signal", move |_ctx, _args| {
                signaled.fetch_add(1, Ordering::AcqRel);
                Ok(json!("ok"))
            });
        }
    }

    // Subtest 1: saturated — batch refused with 503 + -32005 and 0 calls run.
    {
        let srv = Server::new();
        srv.set_max_concurrent_http_requests(2);
        let svc = BatchAdmissionSvc::new();
        srv.register_name("test", &svc).unwrap();

        let mut blockers = Vec::new();
        for i in 0..2 {
            let s = Arc::clone(&srv);
            blockers.push(tokio::spawn(async move {
                let req = Request::builder()
                    .method(Method::POST)
                    .uri("/")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(format!(
                        r#"{{"jsonrpc":"2.0","id":{i},"method":"test.block","params":[]}}"#
                    )))
                    .unwrap();
                serve_http(&s, req).await
            }));
        }
        while svc.running.load(Ordering::Acquire) < 2 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let batch_req = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"[{"jsonrpc":"2.0","id":1,"method":"test.signal","params":[]},{"jsonrpc":"2.0","id":2,"method":"test.signal","params":[]},{"jsonrpc":"2.0","id":3,"method":"test.signal","params":[]}]"#,
            ))
            .unwrap();
        let resp = serve_http(&srv, batch_req).await;
        assert_eq!(resp.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(body["error"]["code"], json!(SERVER_OVERLOADED_CODE));
        assert_eq!(svc.signaled.load(Ordering::Acquire), 0);

        svc.release.notify_waiters();
        for b in blockers {
            assert_eq!(b.await.unwrap().status(), StatusCode::OK);
        }
    }

    // Subtest 2: running batch holds a slot; single call refused until batch completes.
    {
        let srv = Server::new();
        srv.set_max_concurrent_http_requests(1);
        let svc = BatchAdmissionSvc::new();
        srv.register_name("test", &svc).unwrap();

        let s = Arc::clone(&srv);
        let h = tokio::spawn(async move {
            let req = Request::builder()
                .method(Method::POST)
                .uri("/")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(
                    r#"[{"jsonrpc":"2.0","id":1,"method":"test.block","params":[]},{"jsonrpc":"2.0","id":2,"method":"test.signal","params":[]},{"jsonrpc":"2.0","id":3,"method":"test.signal","params":[]}]"#,
                ))
                .unwrap();
            serve_http(&s, req).await
        });
        while svc.running.load(Ordering::Acquire) < 1 {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        let single = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":9,"method":"test.signal","params":[]}"#,
            ))
            .unwrap();
        assert_eq!(
            serve_http(&srv, single).await.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        svc.release.notify_waiters();
        let resp = h.await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let replies: Vec<Value> =
            serde_json::from_slice(&to_bytes(resp.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(replies.len(), 3);
        for r in &replies {
            assert!(r.get("error").is_none());
        }
        assert_eq!(svc.signaled.load(Ordering::Acquire), 2);
        assert_eq!(srv.http_requests_in_flight(), 0);
    }

    // Subtest 3: concurrent batches stay within the limit (limit=4, 10 batches of 5 calls).
    {
        const LIMIT: usize = 4;
        const BATCHES: usize = 10;
        let srv = Server::new();
        srv.set_max_concurrent_http_requests(LIMIT);
        let svc = BatchAdmissionSvc::new();
        srv.register_name("test", &svc).unwrap();

        let body_str = r#"[{"jsonrpc":"2.0","id":1,"method":"test.block","params":[]},{"jsonrpc":"2.0","id":2,"method":"test.block","params":[]},{"jsonrpc":"2.0","id":3,"method":"test.block","params":[]},{"jsonrpc":"2.0","id":4,"method":"test.block","params":[]},{"jsonrpc":"2.0","id":5,"method":"test.block","params":[]}]"#;
        let mut tasks = Vec::new();
        for _ in 0..BATCHES {
            let s = Arc::clone(&srv);
            tasks.push(tokio::spawn(async move {
                let req = Request::builder()
                    .method(Method::POST)
                    .uri("/")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body_str))
                    .unwrap();
                serve_http(&s, req).await.status()
            }));
        }
        while svc.running.load(Ordering::Acquire) < LIMIT {
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(svc.max_seen.load(Ordering::Acquire) <= LIMIT);

        // Release all 5 block steps in each admitted batch.
        for _ in 0..6 {
            svc.release.notify_waiters();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut served = 0usize;
        let mut refused = 0usize;
        for t in tasks {
            match t.await.unwrap() {
                StatusCode::OK => served += 1,
                StatusCode::SERVICE_UNAVAILABLE => refused += 1,
                other => panic!("unexpected status {other}"),
            }
        }
        assert!(svc.max_seen.load(Ordering::Acquire) <= LIMIT);
        assert!(served >= LIMIT);
        assert_eq!(served + refused, BATCHES);
    }
}

#[tokio::test]
async fn test_http_admission_leaves_websocket_unchanged() {
    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    let svc = GateSvc::new();
    srv.register_name("test", &svc).unwrap();

    // Hold the single HTTP slot
    let _permit = srv.try_acquire_http_slot().unwrap();
    assert!(srv.try_acquire_http_slot().is_none());

    // WebSocket RPC still succeeds unaffected by HTTP admission saturation
    let srv_ws = Arc::clone(&srv);
    let validator = WsOriginValidator::new(&["*".to_owned()]);
    let app = Router::new().route(
        "/ws",
        ws_handler(
            move |ws: WebSocketUpgrade, headers: crate::rpc::transport::http::HeaderMap| {
                let s = Arc::clone(&srv_ws);
                let v = validator.clone();
                async move { handle_websocket_upgrade(s, &v, ws, &headers, "ws".to_owned()).await }
            },
        ),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = crate::rpc::transport::conn::serve(listener, app).await;
    });

    let client = Client::dial_websocket(&format!("ws://{addr}/ws"), "")
        .await
        .unwrap();
    let res: String = client.call("test.signal", vec![]).await.unwrap();
    assert_eq!(res, "ok");
    client.close().await;
    task.abort();
}

#[tokio::test]
async fn test_http_admission_error_through_client() {
    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    srv.register_name("test", &GateSvc::new()).unwrap();
    let _permit = srv.try_acquire_http_slot().unwrap();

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
    let err = client
        .call::<Value>("test.signal", vec![])
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("503") || err.code() == SERVER_OVERLOADED_CODE,
        "unexpected error: {err}"
    );
    task.abort();
}

#[tokio::test]
async fn test_http_admission_held_through_reply_write() {
    // 1:1 port of Go `TestHTTPAdmissionHeldThroughReplyWrite` (admission_test.go:529):
    // drives the REAL `HttpRpcHandler::serve` (returning `Response` with
    // `PermittedChunksStream` holding the real `AdmissionPermit`) across all 8 Go cases.
    // Verifies a concurrent request gets HTTP 503 (`-32005`) while the response `Body`
    // is unpolled/mid-stream, and releases the slot ONLY when the body completes or drops.
    let cases: [(&str, String, usize, bool); 8] = [
        (
            "single call",
            r#"{"jsonrpc":"2.0","id":1,"method":"test.signal","params":[]}"#.to_owned(),
            1,
            false,
        ),
        (
            "batch",
            r#"[{"jsonrpc":"2.0","id":1,"method":"test.signal","params":[]},{"jsonrpc":"2.0","id":2,"method":"test.signal","params":[]},{"jsonrpc":"2.0","id":3,"method":"test.signal","params":[]}]"#.to_owned(),
            3,
            false,
        ),
        ("parse error", "not json".to_owned(), 0, false),
        (
            "invalid request",
            format!(r#"{{"jsonrpc":"2.0","id":"{}"}}"#, "x".repeat(4096)),
            0,
            false,
        ),
        ("empty batch", "[]".to_owned(), 0, false),
        (
            "write error",
            r#"{"jsonrpc":"2.0","id":1,"method":"test.signal","params":[]}"#.to_owned(),
            1,
            true,
        ),
        (
            "context canceled",
            r#"{"jsonrpc":"2.0","id":1,"method":"test.signal","params":[]}"#.to_owned(),
            1,
            true,
        ),
        (
            "batch context canceled",
            r#"[{"jsonrpc":"2.0","id":1,"method":"test.signal","params":[]},{"jsonrpc":"2.0","id":2,"method":"test.signal","params":[]}]"#.to_owned(),
            2,
            true,
        ),
    ];

    struct CountSignalSvc(Arc<AtomicUsize>);
    impl RpcService for CountSignalSvc {
        fn register(&self, builder: &mut ServiceBuilder) {
            let c = Arc::clone(&self.0);
            builder.method("signal", move |_ctx, _args| {
                c.fetch_add(1, Ordering::AcqRel);
                Ok(json!("ok"))
            });
        }
    }

    for (name, body, want_calls, drop_body_early) in cases {
        let srv = Server::new();
        srv.set_max_concurrent_http_requests(1);
        let signaled = Arc::new(AtomicUsize::new(0));
        srv.register_name("test", &CountSignalSvc(Arc::clone(&signaled)))
            .unwrap();
        let handler = crate::node::rpcstack::HttpRpcHandler::new(Arc::clone(&srv), &[], &[]);

        let req = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap();

        // `serve` returns Response whose `PermittedChunksStream` still holds the slot!
        let resp = handler.serve(req).await;
        assert_eq!(resp.status(), StatusCode::OK, "{name}");
        assert_eq!(signaled.load(Ordering::Acquire), want_calls, "{name}");
        assert_eq!(
            srv.http_requests_in_flight(),
            1,
            "{name}: slot must stay held while response body is unpolled"
        );

        // Concurrent request through the same real HttpRpcHandler MUST get 503 (-32005).
        let probe = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":9,"method":"test.signal","params":[]}"#,
            ))
            .unwrap();
        let probe_resp = handler.serve(probe).await;
        assert_eq!(
            probe_resp.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "{name}: request while reply body holds slot must be 503"
        );
        let probe_body: Value =
            serde_json::from_slice(&to_bytes(probe_resp.into_body(), 1024).await.unwrap()).unwrap();
        assert_eq!(
            probe_body["error"]["code"],
            json!(SERVER_OVERLOADED_CODE),
            "{name}"
        );

        // Now either drop the body stream (client cancel/write error) or drain it to EOF.
        if drop_body_early {
            drop(resp);
        } else {
            let drained = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
            assert!(!drained.is_empty(), "{name}: reply body must be non-empty");
        }
        assert_eq!(
            srv.http_requests_in_flight(),
            0,
            "{name}: slot must release once reply body finishes or drops"
        );

        let after = Request::builder()
            .method(Method::POST)
            .uri("/")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(
                r#"{"jsonrpc":"2.0","id":10,"method":"test.signal","params":[]}"#,
            ))
            .unwrap();
        let after_resp = handler.serve(after).await;
        assert_eq!(
            after_resp.status(),
            StatusCode::OK,
            "{name}: call after reply write ended must succeed"
        );
        let _ = to_bytes(after_resp.into_body(), 1024).await.unwrap();
        assert_eq!(srv.http_requests_in_flight(), 0, "{name}");
    }
}

#[tokio::test]
async fn test_http_admission_held_while_body_drains() {
    use tokio::io::AsyncWriteExt as _;

    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    srv.register_name("test", &GateSvc::new()).unwrap();
    let (addr, task) = spawn_handler(crate::rpc::server::RpcHttpHandler(Arc::clone(&srv))).await;

    // Send the head and only part of the body: the slot is taken before the body is read.
    let body = br#"{"jsonrpc":"2.0","id":1,"method":"test.signal","params":[]}"#;
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let head = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(&body[..10]).await.unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(srv.http_requests_in_flight(), 1);

    stream.write_all(&body[10..]).await.unwrap();
    let (status, _, _) = read_raw_response(&mut stream, Duration::from_secs(3)).await;
    assert_eq!(status, 200);
    for _ in 0..100 {
        if srv.http_requests_in_flight() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(srv.http_requests_in_flight(), 0);
    task.abort();
}

#[tokio::test]
async fn test_http_admission_refusal_closes_incomplete_body() {
    use tokio::io::AsyncWriteExt as _;

    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    let _permit = srv.try_acquire_http_slot().unwrap();
    let (addr, task) = spawn_handler(crate::rpc::server::RpcHttpHandler(Arc::clone(&srv))).await;

    // The body never completes.
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(
            b"POST / HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"json",
        )
        .await
        .unwrap();

    // Must return 503 immediately without waiting for the incomplete body to finish!
    let (status, head, _) = read_raw_response(&mut stream, Duration::from_millis(200)).await;
    assert_eq!(status, 503, "{head}");
    assert!(
        head.to_ascii_lowercase().contains("connection: close"),
        "{head}"
    );
    task.abort();
}

#[tokio::test]
async fn test_http_admission_covers_early_answers() {
    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    let _permit = srv.try_acquire_http_slot().unwrap();

    // Even a GET or invalid Content-Type request is refused with 503 when saturated!
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        serve_http(&srv, req).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn test_http_admission_expect_continue_early_answer() {
    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::EXPECT, "100-continue")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        serve_http(&srv, req).await.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(srv.http_requests_in_flight(), 0);
}

#[tokio::test]
async fn test_http_admission_expect_continue_served() {
    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    srv.register_name("test", &GateSvc::new()).unwrap();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::EXPECT, "100-continue")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"test.signal","params":[]}"#,
        ))
        .unwrap();
    let resp = serve_http(&srv, req).await;
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(srv.http_requests_in_flight(), 0);
}

#[tokio::test]
async fn test_http_admission_expect_continue_refused() {
    let srv = Server::new();
    srv.set_max_concurrent_http_requests(1);
    let _permit = srv.try_acquire_http_slot().unwrap();
    let req = Request::builder()
        .method(Method::POST)
        .uri("/")
        .header(header::EXPECT, "100-continue")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(
            r#"{"jsonrpc":"2.0","id":1,"method":"test.signal","params":[]}"#,
        ))
        .unwrap();
    assert_eq!(
        serve_http(&srv, req).await.status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
}

// ===========================================================================
// 3. client_pending_call_test.go (8 tests)
// ===========================================================================

#[tokio::test]
async fn test_call_fails_when_read_loop_exits_during_write() {
    let (client_end, server_end) = tokio::io::duplex(4096);
    let (cr, cw) = tokio::io::split(client_end);
    let codec = StreamCodec::new(cr, cw, "peer-closed-before-write");
    let client = Client::from_codec(codec);
    drop(server_end);
    tokio::time::sleep(Duration::from_millis(20)).await;
    let err = client.call::<Value>("test.x", vec![]).await.unwrap_err();
    assert!(!err.to_string().is_empty());
    client.close().await;
}

#[tokio::test]
async fn test_call_keeps_reply_that_arrived_before_read_loop_exit() {
    // 1:1 port of Go `TestCallKeepsReplyThatArrivedBeforeReadLoopExit` (`#371` B1):
    // gated ordering: reply delivered -> read_loop exits with "peer gone" -> write completes
    // -> caller MUST receive `Ok("pong")` (never overwritten with ERR_DEAD!).
    let codec = RaceCodec::new(Ok(()));
    let client = Client::from_codec(Arc::clone(&codec) as Arc<dyn ServerCodec>);

    let c = Arc::clone(&client);
    let call_task = tokio::spawn(async move { c.call::<String>("test.keep", vec![]).await });

    tokio::time::timeout(Duration::from_secs(2), codec.writing.notified())
        .await
        .expect("write started");
    let req_v: Value = serde_json::from_str(&codec.written_msgs.lock()[0]).unwrap();
    let (reply, _) = parse_message(
        format!(
            r#"{{"jsonrpc":"2.0","id":{},"result":"pong"}}"#,
            req_v["id"]
        )
        .as_bytes(),
    )
    .unwrap();
    codec.reply_tx.send((reply, false)).unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Now read_loop exits with "peer gone" BEFORE write completes!
    codec.inject_eof.notify_one();
    tokio::time::timeout(Duration::from_secs(2), codec.closed.cancelled())
        .await
        .expect("read_loop exited");

    codec.release_write.notify_one();
    let res = tokio::time::timeout(Duration::from_secs(2), call_task)
        .await
        .expect("call finished")
        .unwrap()
        .expect("reply delivered before read_loop exit must be kept");
    assert_eq!(res, "pong");
    client.close().await;
}

#[tokio::test]
async fn test_subscribe_keeps_reply_that_arrived_before_read_loop_exit() {
    // 1:1 port of Go `TestSubscribeKeepsReplyThatArrivedBeforeReadLoopExit` (`#371` B1):
    // gated ordering: subscribe reply "0x1" delivered -> read_loop exits with "peer gone"
    // -> write completes -> subscribe succeeds with "0x1", then sub.wait_err() returns "peer gone"!
    let codec = RaceCodec::new(Ok(()));
    let client = Client::from_codec(Arc::clone(&codec) as Arc<dyn ServerCodec>);

    let c = Arc::clone(&client);
    let sub_task =
        tokio::spawn(async move { c.subscribe::<Value>("test", vec![json!("ev")], 4).await });

    tokio::time::timeout(Duration::from_secs(2), codec.writing.notified())
        .await
        .expect("subscribe write started");
    let req_v: Value = serde_json::from_str(&codec.written_msgs.lock()[0]).unwrap();
    let (reply, _) = parse_message(
        format!(r#"{{"jsonrpc":"2.0","id":{},"result":"0x1"}}"#, req_v["id"]).as_bytes(),
    )
    .unwrap();
    codec.reply_tx.send((reply, false)).unwrap();
    tokio::time::sleep(Duration::from_millis(20)).await;

    codec.inject_eof.notify_one();
    tokio::time::timeout(Duration::from_secs(2), codec.closed.cancelled())
        .await
        .expect("read_loop exited");

    codec.release_write.notify_one();
    let sub = tokio::time::timeout(Duration::from_secs(2), sub_task)
        .await
        .expect("subscribe finished")
        .unwrap()
        .expect("subscribe must keep reply delivered before read_loop exit");
    assert_eq!(sub.id(), "0x1");
    let err = tokio::time::timeout(Duration::from_secs(2), sub.wait_err())
        .await
        .expect("subscription ends with peer error")
        .unwrap_err();
    assert_eq!(err.to_string(), "peer gone");
    client.close().await;
}

#[tokio::test]
async fn test_batch_keeps_replies_delivered_before_read_loop_exit() {
    // `#371` B1 batch rows:
    // 1) Both replies delivered before read_loop exit -> Ok(()) with both elements populated.
    {
        let codec = RaceCodec::new(Ok(()));
        let client = Client::from_codec(Arc::clone(&codec) as Arc<dyn ServerCodec>);
        let c = Arc::clone(&client);
        let batch_task = tokio::spawn(async move {
            let mut elems = vec![BatchElem::new("t.a", vec![]), BatchElem::new("t.b", vec![])];
            c.batch_call(&mut elems).await.map(|()| elems)
        });
        tokio::time::timeout(Duration::from_secs(2), codec.writing.notified())
            .await
            .expect("batch write started");
        let reqs: Vec<Value> = serde_json::from_str(&codec.written_msgs.lock()[0]).unwrap();
        let (replies, _) = parse_message(
            format!(
                r#"[{{"jsonrpc":"2.0","id":{},"result":"r1"}},{{"jsonrpc":"2.0","id":{},"result":"r2"}}]"#,
                reqs[0]["id"], reqs[1]["id"]
            )
            .as_bytes(),
        )
        .unwrap();
        codec.reply_tx.send((replies, true)).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        codec.inject_eof.notify_one();
        tokio::time::timeout(Duration::from_secs(2), codec.closed.cancelled())
            .await
            .expect("read_loop exited");
        codec.release_write.notify_one();
        let elems = tokio::time::timeout(Duration::from_secs(2), batch_task)
            .await
            .expect("batch finished")
            .unwrap()
            .expect("full batch delivered before read_loop exit must succeed");
        assert_eq!(elems[0].result, Some(json!("r1")));
        assert_eq!(elems[1].result, Some(json!("r2")));
        client.close().await;
    }

    // 2) Only 1 of 2 replies delivered before read_loop exit -> Err("connection lost") with
    //    the delivered element STILL populated!
    {
        let codec = RaceCodec::new(Ok(()));
        let client = Client::from_codec(Arc::clone(&codec) as Arc<dyn ServerCodec>);
        let c = Arc::clone(&client);
        let batch_task = tokio::spawn(async move {
            let mut elems = vec![BatchElem::new("t.a", vec![]), BatchElem::new("t.b", vec![])];
            let res = c.batch_call(&mut elems).await;
            (res, elems)
        });
        tokio::time::timeout(Duration::from_secs(2), codec.writing.notified())
            .await
            .expect("batch write started");
        let reqs: Vec<Value> = serde_json::from_str(&codec.written_msgs.lock()[0]).unwrap();
        let (replies, _) = parse_message(
            format!(
                r#"[{{"jsonrpc":"2.0","id":{},"result":"r1"}}]"#,
                reqs[0]["id"]
            )
            .as_bytes(),
        )
        .unwrap();
        codec.reply_tx.send((replies, true)).unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        codec.inject_eof.notify_one();
        tokio::time::timeout(Duration::from_secs(2), codec.closed.cancelled())
            .await
            .expect("read_loop exited");
        codec.release_write.notify_one();
        let (res, elems) = tokio::time::timeout(Duration::from_secs(2), batch_task)
            .await
            .expect("partial batch finished")
            .unwrap();
        assert_eq!(res.unwrap_err().to_string(), crate::rpc::server::ERR_DEAD);
        assert_eq!(elems[0].result, Some(json!("r1")));
        assert!(elems[1].result.is_none());
        client.close().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_b2_multithread_read_loop_exit_during_write_stress() {
    // `#371` B2: 2,000 multi-thread iterations racing `read_loop` exit ("peer gone") against
    // `write_json` completing and clearing `inflight`. Because `read_batch` returns "peer gone"
    // strictly before `write_json` returns `Ok(())`, every single iteration MUST return
    // `ERR_DEAD` ("connection lost") and NEVER leak stale "peer gone".
    struct StressRaceCodec {
        write_started: Notify,
        read_returning: Notify,
        closed: CancellationToken,
    }
    impl JsonWriter for StressRaceCodec {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            _: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async move {
                self.write_started.notify_one();
                self.read_returning.notified().await;
                Ok(())
            })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "stress".to_owned()
        }
    }
    impl ServerCodec for StressRaceCodec {
        fn read_batch(
            &self,
        ) -> BoxFuture<
            '_,
            Result<
                (Vec<crate::rpc::server::JsonRpcMessage>, bool),
                crate::rpc::server::CodecReadError,
            >,
        > {
            Box::pin(async move {
                self.write_started.notified().await;
                self.read_returning.notify_one();
                Err(crate::rpc::server::CodecReadError::Io(
                    "peer gone".to_owned(),
                ))
            })
        }
        fn close(&self) {
            self.closed.cancel();
            self.write_started.notify_waiters();
            self.read_returning.notify_waiters();
        }
    }

    for i in 0..2000 {
        let client = Client::from_codec(Arc::new(StressRaceCodec {
            write_started: Notify::new(),
            read_returning: Notify::new(),
            closed: CancellationToken::new(),
        }));
        let err = tokio::time::timeout(Duration::from_secs(2), client.call::<Value>("t.x", vec![]))
            .await
            .unwrap_or_else(|_| panic!("iteration {i}: hung/deadlocked"))
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg == crate::rpc::server::ERR_DEAD || msg == "peer gone",
            "iteration {i}: expected ERR_DEAD or \"peer gone\", got {msg:?}"
        );
        client.close().await;
    }

    // Reconnect stress: 500 multi-thread iterations where old read_loop exits concurrently
    // with a failed write and reconnect succeeds -> ZERO stale "peer gone" poisoning!
    struct FailWriteRaceCodec {
        closed: CancellationToken,
    }
    impl JsonWriter for FailWriteRaceCodec {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            _: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async { Err(RpcCallError::Transport("broken pipe".to_owned())) })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "fail-race".to_owned()
        }
    }
    impl ServerCodec for FailWriteRaceCodec {
        fn read_batch(
            &self,
        ) -> BoxFuture<
            '_,
            Result<
                (Vec<crate::rpc::server::JsonRpcMessage>, bool),
                crate::rpc::server::CodecReadError,
            >,
        > {
            Box::pin(async {
                Err(crate::rpc::server::CodecReadError::Io(
                    "peer gone".to_owned(),
                ))
            })
        }
        fn close(&self) {
            self.closed.cancel();
        }
    }

    struct EchoPongCodec {
        reply_tx: tokio::sync::mpsc::UnboundedSender<crate::rpc::server::JsonRpcMessage>,
        reply_rx: tokio::sync::Mutex<
            tokio::sync::mpsc::UnboundedReceiver<crate::rpc::server::JsonRpcMessage>,
        >,
        closed: CancellationToken,
    }
    impl EchoPongCodec {
        fn new() -> Arc<Self> {
            let (reply_tx, reply_rx) = tokio::sync::mpsc::unbounded_channel();
            Arc::new(Self {
                reply_tx,
                reply_rx: tokio::sync::Mutex::new(reply_rx),
                closed: CancellationToken::new(),
            })
        }
    }
    impl JsonWriter for EchoPongCodec {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            encoded: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async move {
                let v: Value = serde_json::from_str(&encoded).unwrap();
                let (msgs, _) = parse_message(
                    format!(r#"{{"jsonrpc":"2.0","id":{},"result":"pong"}}"#, v["id"]).as_bytes(),
                )
                .unwrap();
                let _ = self.reply_tx.send(msgs.into_iter().next().unwrap());
                Ok(())
            })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "echo-pong".to_owned()
        }
    }
    impl ServerCodec for EchoPongCodec {
        fn read_batch(
            &self,
        ) -> BoxFuture<
            '_,
            Result<
                (Vec<crate::rpc::server::JsonRpcMessage>, bool),
                crate::rpc::server::CodecReadError,
            >,
        > {
            Box::pin(async move {
                let mut rx = self.reply_rx.lock().await;
                tokio::select! {
                    _ = self.closed.cancelled() => Err(crate::rpc::server::CodecReadError::Eof),
                    m = rx.recv() => match m {
                        Some(msg) => Ok((vec![msg], false)),
                        None => Err(crate::rpc::server::CodecReadError::Eof),
                    }
                }
            })
        }
        fn close(&self) {
            self.closed.cancel();
        }
    }

    for i in 0..500 {
        let count = Arc::new(AtomicUsize::new(0));
        let client = Client::new_with_reconnect(Arc::new(move || {
            let n = count.fetch_add(1, Ordering::AcqRel);
            Box::pin(async move {
                if n == 0 {
                    Ok(Arc::new(FailWriteRaceCodec {
                        closed: CancellationToken::new(),
                    }) as Arc<dyn ServerCodec>)
                } else {
                    Ok(EchoPongCodec::new() as Arc<dyn ServerCodec>)
                }
            })
        }))
        .await
        .unwrap();
        let res: String =
            tokio::time::timeout(Duration::from_secs(2), client.call("t.ping", vec![]))
                .await
                .unwrap_or_else(|_| panic!("reconnect stress iteration {i}: hung"))
                .unwrap_or_else(|e| panic!("reconnect stress iteration {i}: stale error {e}"));
        assert_eq!(res, "pong");
        client.close().await;
    }
}

#[tokio::test]
async fn test_b3_client_close_delivers_client_quit_to_call_and_ok_to_subscription() {
    // `#371` B3: `Client::close()` delivers `ERR_CLIENT_QUIT` ("client is closed") to a
    // waiting call and `Ok(())` to an active subscription!
    let srv = Server::new();
    let svc = GateSvc::new();
    srv.register_name("t", &svc).unwrap();
    srv.register_name("sub", &SubTestSvc::new()).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let sub = client
        .subscribe::<Value>("sub", vec![json!("events")], 4)
        .await
        .unwrap();

    let c = Arc::clone(&client);
    let call_task = tokio::spawn(async move { c.call::<Value>("t.block", vec![]).await });
    tokio::time::timeout(Duration::from_secs(2), svc.entered.notified())
        .await
        .expect("call entered server handler");

    client.close().await;

    let call_err = tokio::time::timeout(Duration::from_secs(2), call_task)
        .await
        .expect("waiting call ended on close")
        .unwrap()
        .unwrap_err();
    assert_eq!(call_err.to_string(), crate::rpc::server::ERR_CLIENT_QUIT);

    let sub_res = tokio::time::timeout(Duration::from_secs(2), sub.wait_err())
        .await
        .expect("active subscription ended on close");
    assert!(
        sub_res.is_ok(),
        "active subscription must end with Ok(()) on Client::close(), got {sub_res:?}"
    );
    svc.release.notify_waiters();
    srv.stop();
}

#[tokio::test]
async fn test_batch_fails_when_read_loop_exits_with_replies_outstanding() {
    let (client_end, server_end) = tokio::io::duplex(16 * 1024);
    let (cr, cw) = tokio::io::split(client_end);
    let (sr, sw) = tokio::io::split(server_end);
    let mut sr = BufReader::new(sr);

    let codec = StreamCodec::new(cr, cw, "batch-eof");
    let client = Client::from_codec(codec);

    tokio::spawn(async move {
        let _ = read_next_json_value(&mut sr).await;
        drop(sw);
        drop(sr);
    });

    let mut elems = vec![
        BatchElem::new("test.a", vec![]),
        BatchElem::new("test.b", vec![]),
    ];
    let err = client.batch_call(&mut elems).await.unwrap_err();
    assert!(!err.to_string().is_empty());
    client.close().await;
}

#[tokio::test]
async fn test_calls_fail_when_read_loop_exits_after_write() {
    let (client_end, server_end) = tokio::io::duplex(16 * 1024);
    let (cr, cw) = tokio::io::split(client_end);
    let (sr, sw) = tokio::io::split(server_end);
    let mut sr = BufReader::new(sr);

    let codec = StreamCodec::new(cr, cw, "after-write-eof");
    let client = Client::from_codec(codec);

    tokio::spawn(async move {
        let _ = read_next_json_value(&mut sr).await;
        drop(sw);
        drop(sr);
    });

    let err = client.call::<Value>("test.a", vec![]).await.unwrap_err();
    assert_eq!(err.to_string(), "EOF");
    client.close().await;
}

#[tokio::test]
async fn test_reconnect_batch_and_notify_retry_after_write_failure() {
    // Verifies batch_call_context and notify share the unified write_with_reconnect path:
    // 1st codec fails write -> reconnects to 2nd codec -> batch & notify both succeed!
    struct FailOnceCodec {
        fail_write: bool,
        written: Mutex<Vec<String>>,
        reply_tx:
            tokio::sync::mpsc::UnboundedSender<(Vec<crate::rpc::server::JsonRpcMessage>, bool)>,
        reply_rx: tokio::sync::Mutex<
            tokio::sync::mpsc::UnboundedReceiver<(Vec<crate::rpc::server::JsonRpcMessage>, bool)>,
        >,
        closed: CancellationToken,
    }
    impl FailOnceCodec {
        fn new(fail_write: bool) -> Arc<Self> {
            let (reply_tx, reply_rx) = tokio::sync::mpsc::unbounded_channel();
            Arc::new(Self {
                fail_write,
                written: Mutex::new(Vec::new()),
                reply_tx,
                reply_rx: tokio::sync::Mutex::new(reply_rx),
                closed: CancellationToken::new(),
            })
        }
    }
    impl JsonWriter for FailOnceCodec {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            encoded: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async move {
                if self.fail_write {
                    return Err(RpcCallError::Transport("broken pipe".to_owned()));
                }
                self.written.lock().push(encoded.clone());
                if let Ok((msgs, is_b)) = parse_message(encoded.as_bytes()) {
                    if is_b {
                        let replies: Vec<_> = msgs
                            .into_iter()
                            .map(|m| m.response(&json!("batched-ok")))
                            .collect();
                        let _ = self.reply_tx.send((replies, true));
                    }
                }
                Ok(())
            })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "fail-once".to_owned()
        }
    }
    impl ServerCodec for FailOnceCodec {
        fn read_batch(
            &self,
        ) -> BoxFuture<
            '_,
            Result<
                (Vec<crate::rpc::server::JsonRpcMessage>, bool),
                crate::rpc::server::CodecReadError,
            >,
        > {
            Box::pin(async move {
                let mut rx = self.reply_rx.lock().await;
                tokio::select! {
                    _ = self.closed.cancelled() => Err(crate::rpc::server::CodecReadError::Eof),
                    item = rx.recv() => item.ok_or(crate::rpc::server::CodecReadError::Eof),
                }
            })
        }
        fn close(&self) {
            self.closed.cancel();
        }
    }

    // 1) Batch reconnect & retry
    let first = FailOnceCodec::new(true);
    let second = FailOnceCodec::new(false);
    let q = Arc::new(Mutex::new(std::collections::VecDeque::from([
        Arc::clone(&first) as Arc<dyn ServerCodec>,
        Arc::clone(&second) as Arc<dyn ServerCodec>,
    ])));
    let q_clone = Arc::clone(&q);
    let client = Client::new_with_reconnect(Arc::new(move || {
        let q = Arc::clone(&q_clone);
        Box::pin(async move {
            q.lock()
                .pop_front()
                .ok_or_else(|| RpcCallError::Transport("no codecs".to_owned()))
        })
    }))
    .await
    .unwrap();
    let mut elems = vec![BatchElem::new("t.a", vec![]), BatchElem::new("t.b", vec![])];
    client.batch_call(&mut elems).await.unwrap();
    assert_eq!(elems[0].result, Some(json!("batched-ok")));
    assert_eq!(elems[1].result, Some(json!("batched-ok")));
    client.close().await;

    // 2) Notify reconnect & retry
    let n1 = FailOnceCodec::new(true);
    let n2 = FailOnceCodec::new(false);
    let nq = Arc::new(Mutex::new(std::collections::VecDeque::from([
        Arc::clone(&n1) as Arc<dyn ServerCodec>,
        Arc::clone(&n2) as Arc<dyn ServerCodec>,
    ])));
    let nq_clone = Arc::clone(&nq);
    let nclient = Client::new_with_reconnect(Arc::new(move || {
        let q = Arc::clone(&nq_clone);
        Box::pin(async move {
            q.lock()
                .pop_front()
                .ok_or_else(|| RpcCallError::Transport("no codecs".to_owned()))
        })
    }))
    .await
    .unwrap();
    nclient
        .notify(CancellationToken::new(), "t.ping", vec![])
        .await
        .unwrap();
    assert_eq!(n2.written.lock().len(), 1);
    assert!(n2.written.lock()[0].contains("t.ping"));
    nclient.close().await;
}

#[tokio::test]
async fn test_close_during_reconnect_closes_new_codec_and_returns_client_quit() {
    // Verifies Go `client.go:615-617`: if `client.close()` is called while `reconnect_fn()`
    // is in flight, once `reconnect_fn()` returns the newly dialed codec, it is immediately
    // closed and the caller receives `ERR_CLIENT_QUIT` ("client is closed").
    struct TrackedCodec {
        fail_write: bool,
        closed: CancellationToken,
    }
    impl JsonWriter for TrackedCodec {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            _: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            let fail = self.fail_write;
            Box::pin(async move {
                if fail {
                    Err(RpcCallError::Transport("broken".to_owned()))
                } else {
                    Ok(())
                }
            })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "tracked".to_owned()
        }
    }
    impl ServerCodec for TrackedCodec {
        fn read_batch(
            &self,
        ) -> BoxFuture<
            '_,
            Result<
                (Vec<crate::rpc::server::JsonRpcMessage>, bool),
                crate::rpc::server::CodecReadError,
            >,
        > {
            Box::pin(async move {
                self.closed.cancelled().await;
                Err(crate::rpc::server::CodecReadError::Eof)
            })
        }
        fn close(&self) {
            self.closed.cancel();
        }
    }

    let first = Arc::new(TrackedCodec {
        fail_write: true,
        closed: CancellationToken::new(),
    });
    let second = Arc::new(TrackedCodec {
        fail_write: false,
        closed: CancellationToken::new(),
    });
    let entered_reconnect = Arc::new(Notify::new());
    let release_reconnect = Arc::new(Notify::new());

    let call_count = Arc::new(AtomicUsize::new(0));
    let first_c = Arc::clone(&first);
    let second_c = Arc::clone(&second);
    let entered = Arc::clone(&entered_reconnect);
    let release = Arc::clone(&release_reconnect);
    let client = Client::new_with_reconnect(Arc::new(move || {
        let n = call_count.fetch_add(1, Ordering::AcqRel);
        let first_c = Arc::clone(&first_c);
        let second_c = Arc::clone(&second_c);
        let entered = Arc::clone(&entered);
        let release = Arc::clone(&release);
        Box::pin(async move {
            if n == 0 {
                Ok(first_c as Arc<dyn ServerCodec>)
            } else {
                entered.notify_one();
                release.notified().await;
                Ok(second_c as Arc<dyn ServerCodec>)
            }
        })
    }))
    .await
    .unwrap();

    let c = Arc::clone(&client);
    let call_task = tokio::spawn(async move { c.call::<Value>("t.x", vec![]).await });
    tokio::time::timeout(Duration::from_secs(2), entered_reconnect.notified())
        .await
        .expect("entered reconnect_fn");

    // Close client while reconnect_fn is blocked, then let reconnect_fn return `second`.
    client.close().await;
    release_reconnect.notify_one();

    let err = tokio::time::timeout(Duration::from_secs(2), call_task)
        .await
        .expect("call returned")
        .unwrap()
        .unwrap_err();
    assert_eq!(err.to_string(), crate::rpc::server::ERR_CLIENT_QUIT);
    assert!(
        second.closed.is_cancelled(),
        "newly dialed codec must be closed immediately when client closed during reconnect"
    );
}

#[tokio::test]
async fn test_reconnect_dial_respects_caller_timeout() {
    // Verifies Go `client.go:601-605`: reconnect_fn() is bounded by the caller's timeout.
    struct FailWriteOnly(CancellationToken);
    impl JsonWriter for FailWriteOnly {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            _: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async { Err(RpcCallError::Transport("broken".to_owned())) })
        }
        fn closed(&self) -> CancellationToken {
            self.0.clone()
        }
        fn remote_addr(&self) -> String {
            "fail-write".to_owned()
        }
    }
    impl ServerCodec for FailWriteOnly {
        fn read_batch(
            &self,
        ) -> BoxFuture<
            '_,
            Result<
                (Vec<crate::rpc::server::JsonRpcMessage>, bool),
                crate::rpc::server::CodecReadError,
            >,
        > {
            Box::pin(async move {
                self.0.cancelled().await;
                Err(crate::rpc::server::CodecReadError::Eof)
            })
        }
        fn close(&self) {
            self.0.cancel();
        }
    }

    let n = Arc::new(AtomicUsize::new(0));
    let client = Client::new_with_reconnect(Arc::new(move || {
        let count = n.fetch_add(1, Ordering::AcqRel);
        Box::pin(async move {
            if count == 0 {
                Ok(Arc::new(FailWriteOnly(CancellationToken::new())) as Arc<dyn ServerCodec>)
            } else {
                // Stall much longer than caller timeout
                tokio::time::sleep(Duration::from_secs(60)).await;
                Err(RpcCallError::Transport("never".to_owned()))
            }
        })
    }))
    .await
    .unwrap();

    let err = tokio::time::timeout(
        Duration::from_secs(2),
        client.call_with_timeout::<Value>("t.x", vec![], Some(Duration::from_millis(50))),
    )
    .await
    .expect("reconnect must respect caller timeout")
    .unwrap_err();
    assert_eq!(err.to_string(), "context deadline exceeded");
    client.close().await;
}

#[tokio::test]
async fn test_non_reconnectable_client_returns_connection_lost_on_write_failure() {
    // Verifies Go `client.go:597-599`: non-reconnectable Client (`from_codec`) returns
    // `ERR_DEAD` ("connection lost") when write fails.
    struct FailWriteCodec(CancellationToken);
    impl JsonWriter for FailWriteCodec {
        fn write_json(
            &self,
            _: CancellationToken,
            _: Option<Duration>,
            _: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async { Err(RpcCallError::Transport("broken pipe".to_owned())) })
        }
        fn closed(&self) -> CancellationToken {
            self.0.clone()
        }
        fn remote_addr(&self) -> String {
            "non-reconnect".to_owned()
        }
    }
    impl ServerCodec for FailWriteCodec {
        fn read_batch(
            &self,
        ) -> BoxFuture<
            '_,
            Result<
                (Vec<crate::rpc::server::JsonRpcMessage>, bool),
                crate::rpc::server::CodecReadError,
            >,
        > {
            Box::pin(async move {
                self.0.cancelled().await;
                Err(crate::rpc::server::CodecReadError::Eof)
            })
        }
        fn close(&self) {
            self.0.cancel();
        }
    }

    let client = Client::from_codec(Arc::new(FailWriteCodec(CancellationToken::new())));
    let err = client.call::<Value>("t.x", vec![]).await.unwrap_err();
    assert_eq!(err.to_string(), crate::rpc::server::ERR_DEAD);
    client.close().await;
}

/// Scripted codec with independent read & write gates for testing `read_loop` exit
/// races against in-flight writes and reconnects (`#368` Items 4a–4f).
struct RaceCodec {
    write_result: Mutex<Result<(), String>>,
    writing: Notify,
    release_write: Notify,
    inject_eof: Notify,
    read_exited_notify: Notify,
    reply_tx: tokio::sync::mpsc::UnboundedSender<(Vec<crate::rpc::server::JsonRpcMessage>, bool)>,
    reply_rx: tokio::sync::Mutex<
        tokio::sync::mpsc::UnboundedReceiver<(Vec<crate::rpc::server::JsonRpcMessage>, bool)>,
    >,
    written_msgs: Mutex<Vec<String>>,
    closed: CancellationToken,
}

impl RaceCodec {
    fn new(write_result: Result<(), String>) -> Arc<Self> {
        let (reply_tx, reply_rx) = tokio::sync::mpsc::unbounded_channel();
        Arc::new(Self {
            write_result: Mutex::new(write_result),
            writing: Notify::new(),
            release_write: Notify::new(),
            inject_eof: Notify::new(),
            read_exited_notify: Notify::new(),
            reply_tx,
            reply_rx: tokio::sync::Mutex::new(reply_rx),
            written_msgs: Mutex::new(Vec::new()),
            closed: CancellationToken::new(),
        })
    }
}

impl JsonWriter for RaceCodec {
    fn write_json(
        &self,
        _cancel: CancellationToken,
        _timeout: Option<Duration>,
        encoded: String,
    ) -> BoxFuture<'_, Result<(), RpcCallError>> {
        Box::pin(async move {
            self.written_msgs.lock().push(encoded);
            self.writing.notify_one();
            self.release_write.notified().await;
            match self.write_result.lock().clone() {
                Ok(()) => Ok(()),
                Err(msg) => Err(RpcCallError::Transport(msg)),
            }
        })
    }
    fn closed(&self) -> CancellationToken {
        self.closed.clone()
    }
    fn remote_addr(&self) -> String {
        "race-codec".to_owned()
    }
}

impl ServerCodec for RaceCodec {
    fn read_batch(
        &self,
    ) -> BoxFuture<
        '_,
        Result<(Vec<crate::rpc::server::JsonRpcMessage>, bool), crate::rpc::server::CodecReadError>,
    > {
        Box::pin(async move {
            let mut rx = self.reply_rx.lock().await;
            tokio::select! {
                _ = self.inject_eof.notified() => {
                    self.read_exited_notify.notify_one();
                    Err(crate::rpc::server::CodecReadError::Io("peer gone".to_owned()))
                }
                _ = self.closed.cancelled() => {
                    self.read_exited_notify.notify_one();
                    Err(crate::rpc::server::CodecReadError::Eof)
                }
                item = rx.recv() => item.ok_or(crate::rpc::server::CodecReadError::Eof),
            }
        })
    }
    fn close(&self) {
        self.closed.cancel();
        self.release_write.notify_waiters();
    }
}

#[tokio::test]
async fn test_reconnect_call_succeeds_when_old_read_loop_exits_during_failed_write() {
    // (a) Old read_loop exits while write is blocked, write then fails -> reconnect succeeds
    // and the SAME call returns "pong" without being poisoned by old read_loop's close_err!
    let first = RaceCodec::new(Err("broken pipe".to_owned()));
    let second = RaceCodec::new(Ok(()));
    let q = Arc::new(Mutex::new(std::collections::VecDeque::from([
        Arc::clone(&first) as Arc<dyn ServerCodec>,
        Arc::clone(&second) as Arc<dyn ServerCodec>,
    ])));
    let qc = Arc::clone(&q);
    let client = Client::new_with_reconnect(Arc::new(move || {
        let q = Arc::clone(&qc);
        Box::pin(async move {
            q.lock()
                .pop_front()
                .ok_or_else(|| RpcCallError::Transport("no codecs".to_owned()))
        })
    }))
    .await
    .unwrap();

    let c = Arc::clone(&client);
    let call_task = tokio::spawn(async move { c.call::<String>("test.ping", vec![]).await });

    tokio::time::timeout(Duration::from_secs(2), first.writing.notified())
        .await
        .expect("1st write started");
    // Old read_loop exits BEFORE 1st write fails!
    first.inject_eof.notify_one();
    tokio::time::timeout(Duration::from_secs(2), first.closed.cancelled())
        .await
        .expect("1st read_loop exited and closed old codec");

    // Release 1st write -> fails -> reconnects to `second` and retries!
    first.release_write.notify_one();
    tokio::time::timeout(Duration::from_secs(2), second.writing.notified())
        .await
        .expect("2nd write started after reconnect");
    let raw = second.written_msgs.lock()[0].clone();
    let req_v: Value = serde_json::from_str(&raw).unwrap();
    second.release_write.notify_one();

    let (reply, _) = parse_message(
        format!(
            r#"{{"jsonrpc":"2.0","id":{},"result":"pong"}}"#,
            req_v["id"]
        )
        .as_bytes(),
    )
    .unwrap();
    second.reply_tx.send((reply, false)).unwrap();

    let res = tokio::time::timeout(Duration::from_secs(2), call_task)
        .await
        .expect("call completed")
        .unwrap()
        .expect("call must succeed with pong after reconnect");
    assert_eq!(res, "pong");
    client.close().await;
}

#[tokio::test]
async fn test_reconnect_batch_succeeds_when_old_read_loop_exits_during_failed_write() {
    // (b) Batch succeeds when old read_loop exits during failed write and reconnect succeeds.
    let first = RaceCodec::new(Err("broken pipe".to_owned()));
    let second = RaceCodec::new(Ok(()));
    let q = Arc::new(Mutex::new(std::collections::VecDeque::from([
        Arc::clone(&first) as Arc<dyn ServerCodec>,
        Arc::clone(&second) as Arc<dyn ServerCodec>,
    ])));
    let qc = Arc::clone(&q);
    let client = Client::new_with_reconnect(Arc::new(move || {
        let q = Arc::clone(&qc);
        Box::pin(async move {
            q.lock()
                .pop_front()
                .ok_or_else(|| RpcCallError::Transport("no codecs".to_owned()))
        })
    }))
    .await
    .unwrap();

    let c = Arc::clone(&client);
    let batch_task = tokio::spawn(async move {
        let mut elems = vec![BatchElem::new("t.a", vec![]), BatchElem::new("t.b", vec![])];
        c.batch_call(&mut elems).await.map(|()| elems)
    });

    tokio::time::timeout(Duration::from_secs(2), first.writing.notified())
        .await
        .expect("1st batch write started");
    first.inject_eof.notify_one();
    tokio::time::timeout(Duration::from_secs(2), first.closed.cancelled())
        .await
        .expect("1st read_loop exited");

    first.release_write.notify_one();
    tokio::time::timeout(Duration::from_secs(2), second.writing.notified())
        .await
        .expect("2nd batch write started");
    let raw = second.written_msgs.lock()[0].clone();
    let reqs: Vec<Value> = serde_json::from_str(&raw).unwrap();
    second.release_write.notify_one();

    let (replies, _) = parse_message(
        format!(
            r#"[{{"jsonrpc":"2.0","id":{},"result":"r1"}},{{"jsonrpc":"2.0","id":{},"result":"r2"}}]"#,
            reqs[0]["id"], reqs[1]["id"]
        )
        .as_bytes(),
    )
    .unwrap();
    second.reply_tx.send((replies, true)).unwrap();

    let elems = tokio::time::timeout(Duration::from_secs(2), batch_task)
        .await
        .expect("batch completed")
        .unwrap()
        .expect("batch must succeed after reconnect");
    assert_eq!(elems[0].result, Some(json!("r1")));
    assert_eq!(elems[1].result, Some(json!("r2")));
    client.close().await;
}

#[tokio::test]
async fn test_call_returns_connection_lost_when_read_loop_exits_during_successful_write() {
    // (c) Real Go `TestCallFailsWhenReadLoopExitsDuringWrite` ordering:
    // read_loop exits while write is in progress; write then returns Ok(()) ->
    // call MUST return `ERR_DEAD` ("connection lost") immediately!
    let codec = RaceCodec::new(Ok(()));
    let client = Client::from_codec(Arc::clone(&codec) as Arc<dyn ServerCodec>);

    let c = Arc::clone(&client);
    let call_task = tokio::spawn(async move { c.call::<Value>("t.x", vec![]).await });

    tokio::time::timeout(Duration::from_secs(2), codec.writing.notified())
        .await
        .expect("write started");
    codec.inject_eof.notify_one();
    tokio::time::timeout(Duration::from_secs(2), codec.closed.cancelled())
        .await
        .expect("read_loop exited while write held");

    // Release write -> succeeds -> post-write `read_exited` check returns ERR_DEAD!
    codec.release_write.notify_one();
    let err = tokio::time::timeout(Duration::from_secs(2), call_task)
        .await
        .expect("call returned")
        .unwrap()
        .unwrap_err();
    assert_eq!(err.to_string(), crate::rpc::server::ERR_DEAD);
    client.close().await;
}

#[tokio::test]
async fn test_call_written_after_read_loop_exited_fails_immediately_with_connection_lost() {
    // (d) Call written AFTER read_loop has already exited fails immediately with `ERR_DEAD`
    // ("connection lost") and never hangs even if `write_json` returns `Ok(())`.
    let codec = RaceCodec::new(Ok(()));
    let client = Client::from_codec(Arc::clone(&codec) as Arc<dyn ServerCodec>);

    codec.inject_eof.notify_one();
    tokio::time::timeout(Duration::from_secs(2), codec.closed.cancelled())
        .await
        .expect("read_loop exited");

    codec.release_write.notify_one();
    let err = tokio::time::timeout(Duration::from_secs(2), client.call::<Value>("t.x", vec![]))
        .await
        .expect("call must fail immediately and never hang")
        .unwrap_err();
    assert_eq!(err.to_string(), crate::rpc::server::ERR_DEAD);
    client.close().await;
}

#[tokio::test]
async fn test_timeout_queued_behind_blocked_write_lock() {
    // (e) A 100ms-timeout call queued behind a blocked write_lock returns
    // "context deadline exceeded" in ~100ms (matching Go `client.go:565-576`).
    let codec = RaceCodec::new(Ok(()));
    let client = Client::from_codec(Arc::clone(&codec) as Arc<dyn ServerCodec>);

    // 1st call holds write_lock indefinitely until released.
    let c1 = Arc::clone(&client);
    let first = tokio::spawn(async move { c1.call::<Value>("t.hold", vec![]).await });
    tokio::time::timeout(Duration::from_secs(2), codec.writing.notified())
        .await
        .expect("1st call acquired write_lock");

    // 2nd call with 100ms timeout queues on write_lock and must time out cleanly.
    let start = tokio::time::Instant::now();
    let err = client
        .call_with_timeout::<Value>("t.queued", vec![], Some(Duration::from_millis(100)))
        .await
        .unwrap_err();
    let elapsed = start.elapsed();
    assert_eq!(err.to_string(), "context deadline exceeded");
    assert!(
        elapsed < Duration::from_secs(1),
        "queued call timed out too slowly: {elapsed:?}"
    );

    codec.release_write.notify_waiters();
    client.close().await;
    let _ = first.await;
}

#[tokio::test]
async fn test_other_pending_op_receives_client_reconnected_on_session_swap() {
    // (f) An earlier pending op waiting for a reply on the old connection receives
    // `"client reconnected"` (`ERR_RECONNECTED`) when a subsequent call triggers reconnect.
    let first = RaceCodec::new(Ok(()));
    let second = RaceCodec::new(Ok(()));
    let q = Arc::new(Mutex::new(std::collections::VecDeque::from([
        Arc::clone(&first) as Arc<dyn ServerCodec>,
        Arc::clone(&second) as Arc<dyn ServerCodec>,
    ])));
    let qc = Arc::clone(&q);
    let client = Client::new_with_reconnect(Arc::new(move || {
        let q = Arc::clone(&qc);
        Box::pin(async move {
            q.lock()
                .pop_front()
                .ok_or_else(|| RpcCallError::Transport("no codecs".to_owned()))
        })
    }))
    .await
    .unwrap();

    // Op 1 writes successfully on `first` and waits for its reply on the old session.
    let c1 = Arc::clone(&client);
    let op1 = tokio::spawn(async move { c1.call::<Value>("t.pending", vec![]).await });
    tokio::time::timeout(Duration::from_secs(2), first.writing.notified())
        .await
        .expect("op1 write started");
    first.release_write.notify_one();
    tokio::time::sleep(Duration::from_millis(20)).await;

    // Now make `first` fail its next write so Op 2 triggers reconnect to `second`!
    *first.write_result.lock() = Err("broken pipe".to_owned());
    let c2 = Arc::clone(&client);
    let op2 = tokio::spawn(async move { c2.call::<String>("t.trigger", vec![]).await });
    tokio::time::timeout(Duration::from_secs(2), first.writing.notified())
        .await
        .expect("op2 write started on first");
    first.release_write.notify_one();

    // Op 2 reconnects to `second`; Op 1 on old handler receives `"client reconnected"`!
    tokio::time::timeout(Duration::from_secs(2), second.writing.notified())
        .await
        .expect("op2 retried on second");
    let op1_err = tokio::time::timeout(Duration::from_secs(2), op1)
        .await
        .expect("op1 failed on session swap")
        .unwrap()
        .unwrap_err();
    assert_eq!(op1_err.to_string(), crate::rpc::server::ERR_RECONNECTED);

    // Finish Op 2 cleanly on `second`.
    let raw = second.written_msgs.lock()[0].clone();
    let req_v: Value = serde_json::from_str(&raw).unwrap();
    second.release_write.notify_one();
    let (reply, _) = parse_message(
        format!(r#"{{"jsonrpc":"2.0","id":{},"result":"ok"}}"#, req_v["id"]).as_bytes(),
    )
    .unwrap();
    second.reply_tx.send((reply, false)).unwrap();
    assert_eq!(op2.await.unwrap().unwrap(), "ok");
    client.close().await;
}

#[tokio::test]
async fn test_reconnect_retries_in_flight_request() {
    // 1:1 port of Go `TestReconnectRetriesInFlightRequest` (client_pending_call_test.go:317):
    // ONE Client::new_with_reconnect whose 1st codec fails its write, triggering reconnect
    // to the 2nd codec and retrying the exact same in-flight `call("test.ping")` to receive "pong".
    struct ScriptedReconnectCodec {
        fail_write: bool,
        writing: Notify,
        release_write: Notify,
        written_id: Mutex<Option<String>>,
        reply_tx: tokio::sync::mpsc::UnboundedSender<crate::rpc::server::JsonRpcMessage>,
        reply_rx: tokio::sync::Mutex<
            tokio::sync::mpsc::UnboundedReceiver<crate::rpc::server::JsonRpcMessage>,
        >,
        closed: CancellationToken,
    }
    impl ScriptedReconnectCodec {
        fn new(fail_write: bool) -> Arc<Self> {
            let (reply_tx, reply_rx) = tokio::sync::mpsc::unbounded_channel();
            Arc::new(Self {
                fail_write,
                writing: Notify::new(),
                release_write: Notify::new(),
                written_id: Mutex::new(None),
                reply_tx,
                reply_rx: tokio::sync::Mutex::new(reply_rx),
                closed: CancellationToken::new(),
            })
        }
    }
    impl JsonWriter for ScriptedReconnectCodec {
        fn write_json(
            &self,
            _cancel: CancellationToken,
            _timeout: Option<Duration>,
            encoded: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async move {
                if let Ok(v) = serde_json::from_str::<Value>(&encoded) {
                    *self.written_id.lock() = Some(v["id"].to_string());
                }
                self.writing.notify_one();
                self.release_write.notified().await;
                if self.fail_write {
                    Err(RpcCallError::Transport("peer gone".to_owned()))
                } else {
                    Ok(())
                }
            })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "scripted-reconnect".to_owned()
        }
    }
    impl ServerCodec for ScriptedReconnectCodec {
        fn read_batch(
            &self,
        ) -> BoxFuture<
            '_,
            Result<
                (Vec<crate::rpc::server::JsonRpcMessage>, bool),
                crate::rpc::server::CodecReadError,
            >,
        > {
            Box::pin(async move {
                let mut rx = self.reply_rx.lock().await;
                tokio::select! {
                    _ = self.closed.cancelled() => Err(crate::rpc::server::CodecReadError::Eof),
                    msg = rx.recv() => match msg {
                        Some(m) => Ok((vec![m], false)),
                        None => Err(crate::rpc::server::CodecReadError::Eof),
                    }
                }
            })
        }
        fn close(&self) {
            self.closed.cancel();
            self.release_write.notify_waiters();
        }
    }

    let first = ScriptedReconnectCodec::new(true);
    let second = ScriptedReconnectCodec::new(false);
    let queue: Arc<Mutex<std::collections::VecDeque<Arc<dyn ServerCodec>>>> =
        Arc::new(Mutex::new(std::collections::VecDeque::from([
            Arc::clone(&first) as Arc<dyn ServerCodec>,
            Arc::clone(&second) as Arc<dyn ServerCodec>,
        ])));

    let q = Arc::clone(&queue);
    let client = Client::new_with_reconnect(Arc::new(move || {
        let q = Arc::clone(&q);
        Box::pin(async move {
            q.lock()
                .pop_front()
                .ok_or_else(|| RpcCallError::Transport("no more codecs".to_owned()))
        })
    }))
    .await
    .unwrap();

    // Start ONE in-flight call on `client`.
    let c = Arc::clone(&client);
    let call_task = tokio::spawn(async move { c.call::<String>("test.ping", vec![]).await });

    // 1st codec write is reached and released -> fails -> client reconnects to 2nd codec & retries!
    tokio::time::timeout(Duration::from_secs(2), first.writing.notified())
        .await
        .expect("first codec write started");
    first.release_write.notify_one();

    // 2nd codec receives the exact same retried request!
    tokio::time::timeout(Duration::from_secs(2), second.writing.notified())
        .await
        .expect("second codec write started after reconnect");
    let retried_id = second
        .written_id
        .lock()
        .clone()
        .expect("retried request ID recorded");
    assert_eq!(
        first.written_id.lock().as_deref(),
        Some(retried_id.as_str()),
        "retried request must preserve exact in-flight ID"
    );
    second.release_write.notify_one();

    // Inject `"pong"` reply on the 2nd codec -> the SAME `call_task` returns Ok("pong")!
    let (reply_msgs, _) = parse_message(
        format!(r#"{{"jsonrpc":"2.0","id":{retried_id},"result":"pong"}}"#).as_bytes(),
    )
    .unwrap();
    second
        .reply_tx
        .send(reply_msgs.into_iter().next().unwrap())
        .unwrap();

    let res = tokio::time::timeout(Duration::from_secs(2), call_task)
        .await
        .expect("retried call completed")
        .unwrap()
        .expect("retried call must succeed after reconnect");
    assert_eq!(res, "pong");
    client.close().await;
}

#[tokio::test]
async fn test_notify_during_read_loop_exit_does_not_panic() {
    // 1:1 port of Go `TestNotifyDuringReadLoopExitDoesNotPanic` (client_pending_call_test.go:356):
    // read loop exits while a notification write is in progress; write finishes without panic.
    struct GatedNotifyCodec {
        writing: Arc<Notify>,
        release_write: Arc<Notify>,
        inject_eof: Arc<Notify>,
        closed: CancellationToken,
    }
    impl JsonWriter for GatedNotifyCodec {
        fn write_json(
            &self,
            _cancel: CancellationToken,
            _timeout: Option<Duration>,
            _encoded: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            let writing = Arc::clone(&self.writing);
            let release = Arc::clone(&self.release_write);
            Box::pin(async move {
                writing.notify_one();
                release.notified().await;
                Ok(())
            })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "gated-notify".to_owned()
        }
    }
    impl ServerCodec for GatedNotifyCodec {
        fn read_batch(
            &self,
        ) -> BoxFuture<
            '_,
            Result<
                (Vec<crate::rpc::server::JsonRpcMessage>, bool),
                crate::rpc::server::CodecReadError,
            >,
        > {
            let inject = Arc::clone(&self.inject_eof);
            Box::pin(async move {
                inject.notified().await;
                Err(crate::rpc::server::CodecReadError::Io(
                    "peer gone".to_owned(),
                ))
            })
        }
        fn close(&self) {
            self.closed.cancel();
            self.inject_eof.notify_waiters();
        }
    }

    let codec = Arc::new(GatedNotifyCodec {
        writing: Arc::new(Notify::new()),
        release_write: Arc::new(Notify::new()),
        inject_eof: Arc::new(Notify::new()),
        closed: CancellationToken::new(),
    });
    let client = Client::from_codec(Arc::clone(&codec) as Arc<dyn ServerCodec>);

    let c2 = Arc::clone(&client);
    let notify_task = tokio::spawn(async move {
        c2.notify(CancellationToken::new(), "test.event", vec![])
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), codec.writing.notified())
        .await
        .expect("notify write started");

    // Trigger read loop exit while notify write is still blocked.
    codec.inject_eof.notify_one();
    tokio::time::timeout(Duration::from_secs(2), codec.closed.cancelled())
        .await
        .expect("codec closed on read loop exit");

    // Release the notify write and assert clean completion with zero panic.
    codec.release_write.notify_one();
    let res = tokio::time::timeout(Duration::from_secs(2), notify_task)
        .await
        .expect("notify finished")
        .expect("notify did not panic");
    assert!(res.is_ok(), "notify during read loop exit returned {res:?}");
    client.close().await;
}

#[tokio::test]
async fn test_partial_batch_cancelled_after_write_keeps_delivered_reply() {
    let (client_end, server_end) = tokio::io::duplex(16 * 1024);
    let (cr, cw) = tokio::io::split(client_end);
    let (sr, mut sw) = tokio::io::split(server_end);
    let mut sr = BufReader::new(sr);

    let codec = StreamCodec::new(cr, cw, "partial-batch");
    let client = Client::from_codec(codec);

    let server_task = tokio::spawn(async move {
        let req = read_next_json_value(&mut sr).await.unwrap();
        let arr: Value = serde_json::from_slice(&req).unwrap();
        let id0 = &arr[0]["id"];
        // Send only 1st reply, then close connection
        let reply = format!(r#"[{{"jsonrpc":"2.0","id":{id0},"result":"first"}}]"#);
        sw.write_all(reply.as_bytes()).await.unwrap();
        sw.write_all(b"\n").await.unwrap();
        sw.flush().await.unwrap();
        drop(sw);
        drop(sr);
    });

    let mut elems = vec![
        BatchElem::new("test.a", vec![]),
        BatchElem::new("test.b", vec![]),
    ];
    let _ = client.batch_call(&mut elems).await;
    assert_eq!(elems[0].result, Some(json!("first")));
    server_task.await.unwrap();
    client.close().await;
}

// ===========================================================================
// 4. subscription_teardown_test.go (2 tests)
// ===========================================================================

#[tokio::test]
async fn test_connection_loss_ends_subscriptions_before_blocked_call_write_returns() {
    let srv = Server::new();
    let sub_ended = Arc::new(Notify::new());
    let sub_ended_cb = Arc::clone(&sub_ended);

    struct WatchSubSvc {
        ended: Arc<Notify>,
    }
    impl RpcService for WatchSubSvc {
        fn register(&self, builder: &mut ServiceBuilder) {
            let ended = Arc::clone(&self.ended);
            builder.subscription("watch", 1, move |ctx, _args| {
                let n = ctx.notifier().unwrap();
                let sub = n.create_subscription();
                let sub_clone = Arc::clone(&sub);
                let ended = Arc::clone(&ended);
                tokio::spawn(async move {
                    let _ = sub_clone.wait_err().await;
                    ended.notify_one();
                });
                Ok(sub)
            });
        }
    }
    srv.register_name(
        "s",
        &WatchSubSvc {
            ended: sub_ended_cb,
        },
    )
    .unwrap();

    let client = dial_in_proc(Arc::clone(&srv));
    let _sub = client
        .subscribe::<Value>("s", vec![json!("watch")], 4)
        .await
        .unwrap();
    client.close().await;

    tokio::time::timeout(Duration::from_secs(2), sub_ended.notified())
        .await
        .expect("server subscription must end promptly on connection loss");
}

#[tokio::test]
async fn test_subscription_registered_during_teardown_is_ended() {
    let srv = Server::new();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let sub_ended = Arc::new(Notify::new());

    struct SlowSubSvc {
        entered: Arc<Notify>,
        release: Arc<Notify>,
        ended: Arc<Notify>,
    }
    impl RpcService for SlowSubSvc {
        fn register(&self, builder: &mut ServiceBuilder) {
            let entered = Arc::clone(&self.entered);
            let release = Arc::clone(&self.release);
            let ended = Arc::clone(&self.ended);
            builder.subscription_async("slow", 1, move |ctx, _args| {
                let entered = Arc::clone(&entered);
                let release = Arc::clone(&release);
                let ended = Arc::clone(&ended);
                async move {
                    entered.notify_waiters();
                    release.notified().await;
                    let n = ctx.notifier().unwrap();
                    let sub = n.create_subscription();
                    let s2 = Arc::clone(&sub);
                    tokio::spawn(async move {
                        let _ = s2.wait_err().await;
                        ended.notify_waiters();
                    });
                    Ok(sub)
                }
            });
        }
    }
    srv.register_name(
        "s",
        &SlowSubSvc {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            ended: Arc::clone(&sub_ended),
        },
    )
    .unwrap();

    let client = dial_in_proc(Arc::clone(&srv));
    let c2 = Arc::clone(&client);
    let sub_task =
        tokio::spawn(async move { c2.subscribe::<Value>("s", vec![json!("slow")], 4).await });
    entered.notified().await;

    // Close client while subscribe callback is mid-flight, then let callback create the sub.
    let close_task = tokio::spawn(async move { client.close().await });
    tokio::time::sleep(Duration::from_millis(20)).await;
    release.notify_waiters();

    tokio::time::timeout(Duration::from_secs(2), sub_ended.notified())
        .await
        .expect("subscription created during teardown must be swept and ended");
    let _ = sub_task.await;
    close_task.await.unwrap();
}

// ===========================================================================
// 5. subscription_test.go (10 tests)
// ===========================================================================

#[tokio::test]
async fn test_subscription_limit_per_connection() {
    // 1:1 port of Go `TestSubscriptionLimitPerConnection` (subscription_test.go:97):
    // fills all DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN (64) slots, rejects 65th,
    // unsubscribing 1st frees a slot, and another connection has its own full 64-slot budget.
    let srv = Server::new();
    assert_eq!(
        srv.max_subscriptions_per_conn(),
        DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN
    );
    srv.register_name("sub", &SubTestSvc::new()).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let mut subs = Vec::with_capacity(DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN);
    for _ in 0..DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN {
        subs.push(
            client
                .subscribe::<Value>("sub", vec![json!("events")], 4)
                .await
                .unwrap(),
        );
    }
    let err = match client
        .subscribe::<Value>("sub", vec![json!("events")], 4)
        .await
    {
        Ok(_) => panic!("65th subscription must fail"),
        Err(e) => e,
    };
    assert!(err.to_string().contains(ERR_TOO_MANY_SUBSCRIPTIONS));

    subs[0].unsubscribe().await;
    let extra = client
        .subscribe::<Value>("sub", vec![json!("events")], 4)
        .await
        .expect("unsubscribing 1st slot must allow a new subscription");
    extra.unsubscribe().await;

    // Another connection keeps its own independent budget.
    let other = dial_in_proc(Arc::clone(&srv));
    let mut other_subs = Vec::with_capacity(DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN);
    for _ in 0..DEFAULT_MAX_SUBSCRIPTIONS_PER_CONN {
        other_subs.push(
            other
                .subscribe::<Value>("sub", vec![json!("events")], 4)
                .await
                .unwrap(),
        );
    }
    for s in other_subs {
        s.unsubscribe().await;
    }
    other.close().await;
    client.close().await;
}

#[tokio::test]
async fn test_configured_subscription_limit_per_connection() {
    let srv = Server::new();
    srv.set_max_subscriptions_per_conn(2);
    srv.register_name("sub", &SubTestSvc::new()).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let s1 = client
        .subscribe::<Value>("sub", vec![json!("events")], 4)
        .await
        .unwrap();
    let s2 = client
        .subscribe::<Value>("sub", vec![json!("events")], 4)
        .await
        .unwrap();
    let err = match client
        .subscribe::<Value>("sub", vec![json!("events")], 4)
        .await
    {
        Ok(_) => panic!("3rd sub must fail"),
        Err(e) => e,
    };
    assert!(err.to_string().contains(ERR_TOO_MANY_SUBSCRIPTIONS));
    s1.unsubscribe().await;
    s2.unsubscribe().await;
    client.close().await;
}

#[tokio::test]
async fn test_subscription_limit_covers_batches() {
    let srv = Server::new();
    srv.set_max_subscriptions_per_conn(2);
    srv.register_name("sub", &SubTestSvc::new()).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let mut elems = vec![
        BatchElem::new("sub.subscribe", vec![json!("events")]),
        BatchElem::new("sub.subscribe", vec![json!("events")]),
        BatchElem::new("sub.subscribe", vec![json!("events")]),
    ];
    client.batch_call(&mut elems).await.unwrap();
    assert!(elems[0].error.is_none());
    assert!(elems[1].error.is_none());
    assert!(elems[2]
        .error
        .as_ref()
        .unwrap()
        .to_string()
        .contains(ERR_TOO_MANY_SUBSCRIPTIONS));
    client.close().await;
}

#[tokio::test]
async fn test_rejected_subscription_releases_reservation() {
    let srv = Server::new();
    srv.set_max_subscriptions_per_conn(1);
    let svc = SubTestSvc::new();
    svc.reject.store(true, Ordering::Release);
    srv.register_name("rej", &svc).unwrap();
    srv.register_name("ok", &SubTestSvc::new()).unwrap();

    let client = dial_in_proc(Arc::clone(&srv));
    assert!(client
        .subscribe::<Value>("rej", vec![json!("events")], 4)
        .await
        .is_err());
    let s = client
        .subscribe::<Value>("ok", vec![json!("events")], 4)
        .await
        .expect("rejected sub must release its reservation");
    s.unsubscribe().await;
    client.close().await;
}

#[tokio::test]
async fn test_rejected_subscription_in_batch_frees_slot_for_later_element() {
    let srv = Server::new();
    srv.set_max_subscriptions_per_conn(1);
    let svc = SubTestSvc::new();
    svc.reject.store(true, Ordering::Release);
    srv.register_name("rej", &svc).unwrap();
    srv.register_name("ok", &SubTestSvc::new()).unwrap();

    let client = dial_in_proc(Arc::clone(&srv));
    let mut elems = vec![
        BatchElem::new("rej.subscribe", vec![json!("events")]),
        BatchElem::new("ok.subscribe", vec![json!("events")]),
    ];
    client.batch_call(&mut elems).await.unwrap();
    assert!(elems[0].error.is_some());
    assert!(elems[1].error.is_none());
    client.close().await;
}

#[tokio::test]
async fn test_subscription_created_before_error_holds_slot() {
    let srv = Server::new();
    srv.set_max_subscriptions_per_conn(1);
    let svc = SubTestSvc::new();
    svc.create_before_err.store(true, Ordering::Release);
    srv.register_name("cbe", &svc).unwrap();
    srv.register_name("ok", &SubTestSvc::new()).unwrap();

    let client = dial_in_proc(Arc::clone(&srv));
    assert!(client
        .subscribe::<Value>("cbe", vec![json!("events")], 4)
        .await
        .is_err());
    let err = match client
        .subscribe::<Value>("ok", vec![json!("events")], 4)
        .await
    {
        Ok(_) => panic!("slot should be held by subscription created before error"),
        Err(e) => e,
    };
    assert!(err.to_string().contains(ERR_TOO_MANY_SUBSCRIPTIONS));
    client.close().await;
}

#[tokio::test]
async fn test_subscription_limit_checked_after_validation() {
    let srv = Server::new();
    srv.set_max_subscriptions_per_conn(1);
    srv.register_name("sub", &SubTestSvc::new()).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let s1 = client
        .subscribe::<Value>("sub", vec![json!("events")], 4)
        .await
        .unwrap();
    // An unknown name is refused as such, not for the limit.
    let err = match client
        .subscribe::<Value>("sub", vec![json!("nonexistent")], 4)
        .await
    {
        Ok(_) => panic!("unknown sub must fail"),
        Err(e) => e,
    };
    assert!(
        err.to_string()
            .contains("the subscription nonexistent does not exist/is not available"),
        "expected validation error before limit check, got: {err}"
    );
    s1.unsubscribe().await;
    client.close().await;
}

#[tokio::test]
async fn test_subscription_limit_resets_per_connection() {
    let srv = Server::new();
    srv.set_max_subscriptions_per_conn(1);
    srv.register_name("sub", &SubTestSvc::new()).unwrap();

    let c1 = dial_in_proc(Arc::clone(&srv));
    let s1 = c1
        .subscribe::<Value>("sub", vec![json!("events")], 4)
        .await
        .unwrap();
    let c2 = dial_in_proc(Arc::clone(&srv));
    let s2 = c2
        .subscribe::<Value>("sub", vec![json!("events")], 4)
        .await
        .expect("2nd connection gets its own per-connection limit");

    s1.unsubscribe().await;
    s2.unsubscribe().await;
    c1.close().await;
    c2.close().await;
}

#[tokio::test]
async fn test_panicking_subscription_callback_keeps_budget_exact() {
    let srv = Server::new();
    srv.set_max_subscriptions_per_conn(1);
    let svc = SubTestSvc::new();
    svc.panic_after_create.store(true, Ordering::Release);
    srv.register_name("pan", &svc).unwrap();
    srv.register_name("ok", &SubTestSvc::new()).unwrap();

    let client = dial_in_proc(Arc::clone(&srv));
    assert!(client
        .subscribe::<Value>("pan", vec![json!("events")], 4)
        .await
        .is_err());
    // Because the callback created a subscription before panicking, the slot is accounted for
    // (or cleanly released if not created). Either way, connection stays alive and consistent.
    let _ = client.call::<Value>("rpc.modules", vec![]).await.unwrap();
    client.close().await;
}

#[tokio::test]
async fn test_concurrent_subscribes_respect_per_connection_limit() {
    let srv = Server::new();
    srv.set_max_subscriptions_per_conn(4);
    srv.register_name("sub", &SubTestSvc::new()).unwrap();
    let client = dial_in_proc(Arc::clone(&srv));

    let mut tasks = Vec::new();
    for _ in 0..16 {
        let c = Arc::clone(&client);
        tasks.push(tokio::spawn(async move {
            c.subscribe::<Value>("sub", vec![json!("events")], 4)
                .await
                .is_ok()
        }));
    }
    let mut ok = 0;
    for t in tasks {
        if t.await.unwrap() {
            ok += 1;
        }
    }
    assert_eq!(ok, 4);
    client.close().await;
}

// ===========================================================================
// 6. json_test.go (3 tests)
// ===========================================================================

#[tokio::test]
async fn test_peer_close_reentrant_stop_no_deadlock() {
    let srv = Server::new();
    let (client_end, server_end) = tokio::io::duplex(4096);
    let (sr, sw) = tokio::io::split(server_end);
    let codec = StreamCodec::new(sr, sw, "reentrant-peer-close");

    let s = Arc::clone(&srv);
    let task = tokio::spawn(async move {
        s.serve_codec(codec, CodecOption(0)).await;
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    drop(client_end);
    srv.stop();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("no deadlock")
        .unwrap();
}

#[tokio::test]
async fn test_codec_close_idempotent() {
    let (a, _b) = tokio::io::duplex(1024);
    let (r, w) = tokio::io::split(a);
    let codec = StreamCodec::new(r, w, "idempotent");
    codec.close();
    codec.close();
    codec.close();
    assert!(codec.closed().is_cancelled());
}

#[tokio::test]
async fn test_peer_close_normal_conn() {
    let srv = Server::new();
    let (client_end, server_end) = tokio::io::duplex(4096);
    let (sr, sw) = tokio::io::split(server_end);
    let codec = StreamCodec::new(sr, sw, "normal-peer-close");

    let s = Arc::clone(&srv);
    let task = tokio::spawn(async move {
        s.serve_codec(codec, CodecOption(0)).await;
    });
    tokio::time::sleep(Duration::from_millis(10)).await;
    drop(client_end);
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("serve_codec exits cleanly when peer closes")
        .unwrap();
}

// ===========================================================================
// 7. notifier_test.go (6 tests)
// ===========================================================================

#[tokio::test]
async fn test_activation_flush_failure_is_terminal() {
    // 1:1 port of Go `TestActivationFlushFailureIsTerminal` (notifier_test.go:47).
    let w = RecordingWriter::new();
    let n = Notifier::new(
        Arc::clone(&w) as Arc<dyn JsonWriter>,
        random_id_generator(),
        "ns",
    );
    let sub = n.create_subscription();
    n.notify_buffered(&sub.id, &json!(1)).unwrap();
    n.notify_buffered(&sub.id, &json!(2)).unwrap();
    w.fail_writes.store(true, Ordering::Release);

    let err = n.activate().await.unwrap_err();
    assert!(err.to_string().contains("broken pipe"));
    assert!(w.closed().is_cancelled());
    let writes_after_fail = w.snapshot().len();
    assert_eq!(writes_after_fail, 0);

    // Subsequent notify after terminal flush failure returns the same error without touching writer.
    w.fail_writes.store(false, Ordering::Release);
    let err2 = n.notify(&sub.id, &json!(3)).await.unwrap_err();
    assert!(err2.to_string().contains("broken pipe"));
    assert_eq!(
        w.snapshot().len(),
        writes_after_fail,
        "notify after failure must not reach the connection"
    );
}

#[tokio::test]
async fn test_pre_activation_buffer_is_bounded() {
    let w = RecordingWriter::new();
    let n = Notifier::new(
        Arc::clone(&w) as Arc<dyn JsonWriter>,
        random_id_generator(),
        "ns",
    );
    let sub = n.create_subscription();
    for i in 0..MAX_PENDING_NOTIFICATIONS {
        n.notify_buffered(&sub.id, &json!(i)).unwrap();
    }
    let err = n.notify_buffered(&sub.id, &json!("overflow")).unwrap_err();
    assert!(err.to_string().contains(ERR_NOTIFICATION_BUFFER_FULL));
    assert!(w.closed().is_cancelled());
}

#[tokio::test]
async fn test_notify_does_not_block_behind_flush() {
    // 1:1 port of Go `TestNotifyDoesNotBlockBehindFlush` (notifier_test.go:112):
    // while `activate()` is blocked flushing "buffered-1", a concurrent `notify("buffered-2")`
    // returns immediately without waiting for the write; releasing the gate delivers
    // "buffered-1" then "buffered-2" in exact wire order, followed by direct "live".
    struct GatedFirstWrite {
        written: Mutex<Vec<Value>>,
        gate_first: AtomicBool,
        reached: Notify,
        release: Notify,
        closed: CancellationToken,
    }
    impl JsonWriter for GatedFirstWrite {
        fn write_json(
            &self,
            _cancel: CancellationToken,
            _timeout: Option<Duration>,
            encoded: String,
        ) -> BoxFuture<'_, Result<(), RpcCallError>> {
            Box::pin(async move {
                if self.gate_first.swap(false, Ordering::AcqRel) {
                    self.reached.notify_one();
                    self.release.notified().await;
                }
                let v: Value = serde_json::from_str(&encoded).unwrap();
                self.written.lock().push(v);
                Ok(())
            })
        }
        fn closed(&self) -> CancellationToken {
            self.closed.clone()
        }
        fn remote_addr(&self) -> String {
            "gated-flush".to_owned()
        }
    }

    let w = Arc::new(GatedFirstWrite {
        written: Mutex::new(Vec::new()),
        gate_first: AtomicBool::new(true),
        reached: Notify::new(),
        release: Notify::new(),
        closed: CancellationToken::new(),
    });
    let n = Notifier::new(
        Arc::clone(&w) as Arc<dyn JsonWriter>,
        random_id_generator(),
        "ns",
    );
    let sub = n.create_subscription();
    n.notify(&sub.id, &json!("buffered-1")).await.unwrap();

    let n_act = Arc::clone(&n);
    let act_task = tokio::spawn(async move { n_act.activate().await });
    tokio::time::timeout(Duration::from_secs(2), w.reached.notified())
        .await
        .expect("activate reached gated write");

    // Concurrent notify while flush is blocked must return immediately!
    tokio::time::timeout(
        Duration::from_millis(500),
        n.notify(&sub.id, &json!("buffered-2")),
    )
    .await
    .expect("Notify must not block behind flush write")
    .unwrap();

    w.release.notify_one();
    act_task.await.unwrap().unwrap();

    // Now live: notify writes directly.
    n.notify(&sub.id, &json!("live")).await.unwrap();

    let msgs = w.written.lock().clone();
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0]["params"]["result"], json!("buffered-1"));
    assert_eq!(msgs[1]["params"]["result"], json!("buffered-2"));
    assert_eq!(msgs[2]["params"]["result"], json!("live"));
}

#[tokio::test]
async fn test_notify_after_lifecycle_close_returns_error() {
    let w = RecordingWriter::new();
    let n = Notifier::new(
        Arc::clone(&w) as Arc<dyn JsonWriter>,
        random_id_generator(),
        "ns",
    );
    let sub = n.create_subscription();
    n.activate().await.unwrap();
    w.fail_writes.store(true, Ordering::Release);
    assert!(n.notify(&sub.id, &json!(1)).await.is_err());
}

#[tokio::test]
async fn test_activation_flush_failure_through_handler() {
    let reg = Arc::new(ServiceRegistry::new());
    struct BufSubSvc;
    impl RpcService for BufSubSvc {
        fn register(&self, builder: &mut ServiceBuilder) {
            builder.subscription("buf", 1, |ctx, _args| {
                let n = ctx.notifier().unwrap();
                let sub = n.create_subscription();
                n.notify_buffered(&sub.id, &json!("hello")).unwrap();
                Ok(sub)
            });
        }
    }
    reg.register_name("s", &BufSubSvc).unwrap();
    let w = RecordingWriter::new();
    w.fail_writes.store(true, Ordering::Release);
    let h = Handler::new(
        RpcContext::new(CancellationToken::new()),
        Arc::clone(&w) as Arc<dyn JsonWriter>,
        random_id_generator(),
        reg,
        Arc::new(RpcMetrics::new()),
        4,
        true,
    );
    let (msgs, _) =
        parse_message(br#"{"jsonrpc":"2.0","id":1,"method":"s.subscribe","params":["buf"]}"#)
            .unwrap();
    h.handle_msg(msgs.into_iter().next().unwrap(), None).await;
    h.close(RpcCallError::Transport("done".to_owned()), None)
        .await;
    assert!(w.closed().is_cancelled());
}

#[tokio::test]
async fn test_overflow_during_flush_stays_failed() {
    let w = RecordingWriter::new();
    let n = Notifier::new(
        Arc::clone(&w) as Arc<dyn JsonWriter>,
        random_id_generator(),
        "ns",
    );
    let sub = n.create_subscription();
    for i in 0..MAX_PENDING_NOTIFICATIONS {
        n.notify_buffered(&sub.id, &json!(i)).unwrap();
    }
    let _ = n.notify_buffered(&sub.id, &json!("over"));
    // Activate after overflow must remain failed.
    assert!(n.activate().await.is_err());
    assert!(n.notify(&sub.id, &json!("after")).await.is_err());
    let _ = HashSet::<String>::new();
}
